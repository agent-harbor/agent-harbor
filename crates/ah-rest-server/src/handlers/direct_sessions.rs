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
//!   the same origin update the status, the times and the identity (agent
//!   version and model, host, description); any other — another device, or a
//!   session this server placed or imported itself — is `409`. The row names
//!   its origin's host and description and lists what that machine withholds
//!   (working directory, prompt, repository), which reads back empty rather
//!   than as a placeholder (`runtime_config` below). Each registration is
//!   recorded in the session lifecycle feed (`publish_lifecycle`), which
//!   the rows written here would otherwise bypass.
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

use ah_domain_types::session_handle::SessionName;
use ah_local_db::{DirectSessionRecord, DirectSessions, SessionRecord, TenantContext};
use ah_rest_api_contract::{
    DAEMON_ANSWER_MAX_BYTES, DAEMON_ATTACH_STREAM_CONTENT_TYPE, DAEMON_CHANNEL_HELLO_EVENT,
    DAEMON_CHANNEL_REQUEST_EVENT, DIRECT_SESSION_ORIGIN_HEADER, DaemonChannelHello,
    DaemonDiffAnswer, DirectSessionDaemon, DirectSessionOrigin, DirectSessionRegistered,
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
use tracing::{debug, info, warn};

use crate::config::DeploymentMode;
use crate::daemon_channel::AttachDelivery;
use crate::error::ServerError;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The longest device id accepted.
const MAX_DEVICE_ID_LEN: usize = 128;

/// How a value the hub was not told is logged (`specs/Fleet-Observability.md`
/// § 3.1, AD-AREQ6).
const NOT_REPORTED: &str = "not reported";

/// How a field that does not apply to an event is logged (as opposed to a
/// value the hub was not told, [`NOT_REPORTED`]).
const NOT_APPLICABLE: &str = "-";

/// The session id as it may be logged. A session id is caller-controlled
/// path text that `is_safe_session_id_component` only keeps free of path
/// separators, so it could carry a newline (forging a log line), unbounded
/// length or a token. Only an id of 1-128 ASCII letters, digits, `.`, `_` or
/// `-` that does not look like an Agent Harbor token is echoed; any other is
/// logged as `invalid`.
pub fn loggable_id(session_id: &str) -> &str {
    let plain = !session_id.is_empty()
        && session_id.len() <= MAX_DEVICE_ID_LEN
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !ah_rest_api_contract::redaction::contains_known_secret(session_id);
    if plain { session_id } else { "invalid" }
}

/// Log a refused registration (`specs/Fleet-Observability.md` § 3.3): until
/// now each was answered to the daemon only, so the hub's operator could not
/// tell why a machine's session was missing. A session id that is not
/// [`loggable_id`] is not echoed, and neither is an origin header that did not
/// validate (`origin` is `None` then).
fn log_refused(
    session_id: &str,
    origin: Option<&str>,
    reason: &'static str,
    registered_origin: Option<&str>,
    detail: Option<&str>,
) {
    warn!(
        target: "ah_audit",
        event = "direct_session_registration_refused",
        session_id = %loggable_id(session_id),
        origin_device_id = %origin.unwrap_or(NOT_REPORTED),
        reason = %reason,
        registered_origin = %registered_origin.unwrap_or(NOT_APPLICABLE),
        detail = %detail.unwrap_or(NOT_APPLICABLE),
        "refused a direct session's registration"
    );
}

/// The host a stored `runtime_config` names (see [`runtime_config`]).
fn stored_host(runtime_config: Option<&str>) -> Option<String> {
    let config: serde_json::Value = serde_json::from_str(runtime_config?).ok()?;
    config.get("workspace")?.get("host")?.as_str().map(str::to_string)
}

/// The key a direct session's `runtime_config` keeps the daemon that last
/// registered it under (`specs/Fleet-Observability.md` D6).
const STORED_ORIGIN_KEY: &str = "origin";

/// The origin a stored `runtime_config` names (see [`runtime_config`]):
/// `None` for a session no daemon registered, or one registered before the
/// hub kept it. A stored value that no longer validates is not shown.
pub fn stored_origin(runtime_config: Option<&str>) -> Option<DirectSessionOrigin> {
    let config: serde_json::Value = serde_json::from_str(runtime_config?).ok()?;
    let daemon: DirectSessionDaemon =
        serde_json::from_value(config.get(STORED_ORIGIN_KEY)?.clone()).ok()?;
    daemon.validate().ok()?;
    Some(DirectSessionOrigin { daemon })
}

/// A daemon field as the log shows it. `validate` admitted only ASCII
/// letters, digits and `.`, `+`, `-` or `_` (a commit only hexadecimal
/// digits), so it cannot forge another field.
fn daemon_field(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or(NOT_REPORTED)
}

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

/// Whether `error` from writing a registration's row is a concurrent
/// registration's doing: a unique key it took first, or a name a claim
/// racing this one holds. The message is read too: `sqlx`'s `Any` driver
/// does not forward `is_unique_violation` consistently, and SQLite and
/// PostgreSQL word it differently (as `ah_local_db::branch_workspaces`
/// notes for the same check).
fn is_concurrent_write(error: &ah_local_db::Error) -> bool {
    match error {
        ah_local_db::Error::Database(sqlx::Error::Database(database)) => {
            let message = database.message().to_ascii_lowercase();
            database.is_unique_violation()
                || message.contains("unique constraint")
                || message.contains("duplicate key")
        }
        ah_local_db::Error::SessionNameHeld { .. } | ah_local_db::Error::Conflict(_) => true,
        _ => false,
    }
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
    direct_session_in_org(state, tenant.org_id().as_str(), session_id).await
}

/// [`direct_session`] by organization id.
pub(crate) async fn direct_session_in_org(
    state: &AppState,
    org_id: &str,
    session_id: &str,
) -> Result<Option<DirectSessionRecord>, ServerError> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return Ok(None);
    }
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
    let row = direct_session(state, tenant, session_id)
        .await
        .map_err(IntoResponse::into_response)?;
    require_named_origin(
        row.as_ref().map(|row| row.origin_device_id.as_str()),
        session_id,
        headers,
    )
    .map_err(|refusal| *refusal)
}

/// [`require_direct_upload_origin`] for a caller that knows the session's
/// origin (`None`: not a direct session): HHP-M5's append reads it from the
/// session's ingest slot ([`crate::ingest_facts`]).
pub(crate) fn require_named_origin(
    origin: Option<&str>,
    session_id: &str,
    headers: &HeaderMap,
) -> Result<(), Box<Response>> {
    let Some(origin) = origin else {
        return Ok(());
    };
    let named = headers
        .get(DIRECT_SESSION_ORIGIN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim);
    if named == Some(origin) {
        return Ok(());
    }
    warn!(
        target: "ah_audit",
        event = "direct_session_upload_refused",
        session_id = %loggable_id(session_id),
        "a recording upload of a direct session did not come from the session's origin"
    );
    Err(Box::new(
        ServerError::Forbidden(
            "this session's recording is uploaded only by the machine that registered it"
                .to_string(),
        )
        .into_response(),
    ))
}

/// A direct session is never queued here: nothing on this server would run
/// it, so a status that would make an executor claim it is stored as running.
fn stored_status(status: &SessionStatus) -> SessionStatus {
    match status {
        SessionStatus::Queued | SessionStatus::Provisioning => SessionStatus::Running,
        other => other.clone(),
    }
}

/// The `agent_config` of a direct session, so the API's `Session.agent` names
/// its agent with the version and model its machine reported; `None` for an
/// agent the server does not know by name.
///
/// A version or model the registration does not carry is stored empty — not
/// reported — never as a guess (`unknown`, `latest`); `previous`, the stored
/// configuration a re-registration replaces, keeps one that an earlier
/// registration did report, so a registration that knows less never erases
/// what the server learned.
fn agent_config(
    registration: &DirectSessionRegistration,
    previous: Option<&str>,
) -> Option<String> {
    let software =
        ah_domain_types::AgentSoftware::from_str_flexible(registration.agent.as_deref()?)?;
    let previous = previous
        .and_then(|raw| serde_json::from_str::<ah_domain_types::AgentChoice>(raw).ok())
        .filter(|choice| choice.agent.software == software);
    let reported = |sent: Option<&String>, stored: Option<&String>| {
        sent.or(stored)
            .and_then(|value| ah_rest_api_contract::reported_agent_detail(value))
            .map(str::to_string)
            .unwrap_or_default()
    };
    let choice = ah_domain_types::AgentChoice {
        agent: ah_domain_types::AgentSoftwareBuild {
            software,
            version: reported(
                registration.agent_version.as_ref(),
                previous.as_ref().map(|choice| &choice.agent.version),
            ),
        },
        model: reported(
            registration.model.as_ref(),
            previous.as_ref().map(|choice| &choice.model),
        ),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    serde_json::to_string(&choice).ok()
}

/// The `runtime_config` of a direct session: what `record_to_internal_session`
/// reads back as the API session's workspace, description and withheld
/// fields (`specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`).
///
/// The workspace names only the origin's host: its path is withheld, so it is
/// stored empty rather than as a placeholder, and its provider is empty until
/// the session's own `session_metadata` event names it. The prompt and the
/// repository are withheld too, which the read-back reports instead of filling
/// them with `Unknown task`.
fn runtime_config(registration: &DirectSessionRegistration) -> String {
    let mut workspace = serde_json::Map::new();
    workspace.insert("snapshotProvider".to_string(), json!(""));
    workspace.insert("mountPath".to_string(), json!(""));
    if let Some(host) = registration.host.as_deref() {
        workspace.insert("host".to_string(), json!(host));
    }
    let mut config = serde_json::Map::new();
    config.insert(
        "workspace".to_string(),
        serde_json::Value::Object(workspace),
    );
    if let Some(description) = registration.description.as_deref() {
        config.insert("description".to_string(), json!(description));
    }
    // The Manager's consent its launch recorded, under the key every session's
    // is persisted under, so the evaluation scheduler here enforces it as it
    // does a task's (`specs/Manager-Agent.md` FM-AREQ8).
    if let Some(manager) = registration.manager.as_ref() {
        if let Ok(value) = serde_json::to_value(manager) {
            config.insert(
                crate::models::PERSISTED_MANAGER_REQUEST_KEY.to_string(),
                value,
            );
        }
    }
    // The daemon that registered it, `{}` for one that named none: shown as
    // the session's `origin` (Fleet-Observability.md D6). Replaced by every
    // registration, so it names the daemon now sending.
    config.insert(
        STORED_ORIGIN_KEY.to_string(),
        serde_json::to_value(&registration.daemon).unwrap_or_else(|_| json!({})),
    );
    config.insert(
        "withheld".to_string(),
        json!([
            ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE,
            ah_rest_api_contract::SESSION_WITHHELD_PROMPT,
            ah_rest_api_contract::SESSION_WITHHELD_VCS,
        ]),
    );
    // The upgrade marks its daemon reported, shown while the session runs
    // (`specs/Live-Upgrades.md` § Display); replaced by every registration,
    // so one that omits them clears them.
    let registration = registration.clone().without_marks_unless_running();
    if let Some(marks) = crate::models::reported_upgrade_marks_json(
        registration.runner_behind,
        registration.agent_upgrade_pending,
    ) {
        config.insert(
            crate::models::PERSISTED_REPORTED_UPGRADE_KEY.to_string(),
            marks,
        );
    }
    serde_json::Value::Object(config).to_string()
}

/// The `runtime_config` of a direct session's first registration: the
/// identity ([`runtime_config`]) and what the store claims its handle from
/// (`specs/Session-Handles.md` SH-AREQ5). The name is claimed in the host
/// scope the registration names; a live session there holding it gives the
/// session a generated name rather than refusing the registration, unless
/// the launch passed `--replace` and the registration names its host (one
/// with none is claimed in this server's own scope, where `replace` is not
/// honoured). Re-registrations rewrite the identity, and move the session's
/// name only when it was renamed on its machine (SH-AREQ8,
/// [`crate::session_handles::follow_registered_name`]): the store claims a
/// handle once, when the row is first written.
fn first_runtime_config(registration: &DirectSessionRegistration) -> String {
    let mut config: serde_json::Value = serde_json::from_str(&runtime_config(registration))
        .unwrap_or_else(|_| serde_json::Value::Object(Default::default()));
    if let serde_json::Value::Object(map) = &mut config {
        if let Some(name) = registration.name.as_deref() {
            map.insert(
                ah_local_db::session_handles::RUNTIME_CONFIG_NAME_KEY.to_string(),
                json!(name),
            );
        }
        // A registration naming no host is claimed in this server's own host
        // scope, beside the sessions this server runs itself: there it never
        // takes a name over, or another machine's session could move the
        // handle of one of them.
        if registration.replace && registration.host.is_some() {
            map.insert(
                ah_local_db::session_handles::RUNTIME_CONFIG_REPLACE_KEY.to_string(),
                json!(true),
            );
        }
        map.insert(
            ah_local_db::session_handles::RUNTIME_CONFIG_CONFLICT_KEY.to_string(),
            json!("generate"),
        );
    }
    config.to_string()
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
        agent_config: agent_config(registration, None),
        runtime_config: Some(first_runtime_config(registration)),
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
        // Recorded once, from the first registration (FES-AREQ10): the
        // re-registrations `update_registered` applies never write it.
        origin_front_end: registration.origin_front_end.clone().unwrap_or_default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// `PUT /api/v1/sessions/{id}/direct`.
pub async fn register_direct_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(registration): Json<DirectSessionRegistration>,
) -> Result<Response, Response> {
    single_user_only(&state)?;
    let origin = origin_header(&headers).inspect_err(|_| {
        log_refused(&session_id, None, "missing_origin", None, None);
    })?;
    if !crate::ahr_events::is_safe_session_id_component(&session_id) {
        log_refused(&session_id, Some(&origin), "invalid_session_id", None, None);
        return Err(ServerError::BadRequest(
            ah_rest_api_contract::direct_sessions::INVALID_DIRECT_SESSION_ID.to_string(),
        )
        .into_response());
    }
    if let Err(reason) = registration.validate() {
        // The reason names the field and its rule, never the value sent.
        log_refused(
            &session_id,
            Some(&origin),
            "invalid_registration",
            None,
            Some(&reason),
        );
        return Err(ServerError::BadRequest(reason).into_response());
    }
    let org_id = tenant_ctx.org_id().as_str().to_string();

    let created = match direct_session(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?
    {
        Some(row) if row.origin_device_id != origin => {
            log_refused(
                &session_id,
                Some(&origin),
                "origin_mismatch",
                Some(&row.origin_device_id),
                None,
            );
            return Err(conflict());
        }
        Some(_) => false,
        None => {
            // A session deleted here is not registered again: its origin
            // daemon re-registers a session the server answers `404` for, and
            // a new row would bring the deleted session back to every
            // channel (`specs/Session-Activity-States.md` § Abandoning a
            // session is deleting it). `410` tells the daemon to stop.
            crate::session_deletion::refuse_deleted(&state, &session_id).await.inspect_err(
                |_| log_refused(&session_id, Some(&origin), "session_deleted", None, None),
            )?;
            // A session this server holds that is not a direct one (placed,
            // imported, or created here) is never taken over.
            let existing = ah_local_db::SessionStore::for_database(&state.db, &tenant_ctx)
                .get(&session_id)
                .await
                .map_err(internal)?;
            if existing.is_some() {
                log_refused(
                    &session_id,
                    Some(&origin),
                    "not_a_direct_session",
                    None,
                    None,
                );
                return Err(conflict());
            }
            let record = session_record(&session_id, &registration);
            let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
            let inserted = match ah_local_db::SessionStore::new(state.db.pool(), &tenant_ctx)
                .insert_on(tx.as_mut(), &record)
                .await
            {
                // LRC-AREQ1: the session's launcher on record is the user
                // this registration is authenticated as, the user the
                // registering machine's own device token is issued by, so
                // that the remote proxy's usage records for it are taken.
                Ok(()) => DirectSessions::insert(
                    tx.as_mut(),
                    &org_id,
                    &session_id,
                    &origin,
                    registration.agent.as_deref(),
                    principal
                        .as_ref()
                        .and_then(|Extension(principal)| principal.user_id.as_deref()),
                )
                .await
                .map_err(internal)?,
                // A concurrent registration wrote the row first: read back
                // below. Any other failure (the store, or the handle claim
                // written with the row) is the server's, answered `500`,
                // never a `409` telling the daemon the id is another
                // machine's.
                Err(error) if is_concurrent_write(&error) => false,
                Err(error) => return Err(internal(error)),
            };
            if !inserted {
                drop(tx);
                return match direct_session(&state, &tenant_ctx, &session_id)
                    .await
                    .map_err(IntoResponse::into_response)?
                {
                    Some(row) if row.origin_device_id == origin => {
                        let previous = update_registered(
                            &state,
                            &tenant_ctx,
                            &session_id,
                            &origin,
                            &registration,
                        )
                        .await?;
                        publish_lifecycle(&state, &tenant_ctx, &session_id, Some(previous)).await;
                        registered(&state, &tenant_ctx, StatusCode::OK, &session_id, &origin).await
                    }
                    Some(row) => {
                        log_refused(
                            &session_id,
                            Some(&origin),
                            "origin_mismatch",
                            Some(&row.origin_device_id),
                            None,
                        );
                        Err(conflict())
                    }
                    None => {
                        log_refused(
                            &session_id,
                            Some(&origin),
                            "not_a_direct_session",
                            None,
                            None,
                        );
                        Err(conflict())
                    }
                };
            }
            // The new session's persisted wait state, empty and complete
            // (`crate::wait_state`), with its row: its origin's uploads
            // advance it from its first frame. A multi-tenant server keeps no
            // rows yet.
            if crate::wait_state::kept_on(&state.config) {
                crate::wait_state::create_live_in_tx(
                    tx.as_mut(),
                    &session_id,
                    Some(org_id.clone()),
                    None,
                    Some(stored_status(&registration.status)),
                )
                .await
                .map_err(|error| {
                    ServerError::Internal(format!("creating the wait-state row: {error:#}"))
                        .into_response()
                })?;
            }
            tx.commit().await.map_err(|e| internal(e.into()))?;
            crate::ingest_facts::invalidate(&state, &session_id);
            info!(
                target: "ah_audit",
                event = "direct_session_registered",
                session_id = %loggable_id(&session_id),
                origin_device_id = %origin,
                host = %registration.host.as_deref().unwrap_or(NOT_REPORTED),
                agent = %registration.agent.as_deref().unwrap_or(NOT_REPORTED),
                status = %stored_status(&registration.status),
                daemon_version = %daemon_field(&registration.daemon.version),
                daemon_commit = %daemon_field(&registration.daemon.commit),
                daemon_instance = %daemon_field(&registration.daemon.instance),
                "registered a session that runs on another machine"
            );
            true
        }
    };
    // `None` for a creation, else the status the row held before.
    let previous = if created {
        None
    } else {
        Some(update_registered(&state, &tenant_ctx, &session_id, &origin, &registration).await?)
    };
    publish_lifecycle(&state, &tenant_ctx, &session_id, previous).await;
    // The first registration claims the session's handle, which may take a
    // bound one over (`--replace`): each responsibility's standing digest
    // entry follows its holder (Agent-Notification-Channel.md ANC-AREQ3).
    if created && registration.name.is_some() {
        crate::responsibility_feed::restate_every_bound(&state, &org_id);
    }
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    registered(&state, &tenant_ctx, status, &session_id, &origin).await
}

/// Record a registration in the session store's lifecycle journal, the
/// source of `GET /api/v1/session-lifecycle/events`: a first registration
/// as the session's creation (`previous` is `None`), a re-registration as
/// its current status, `previous` being the status the row held before it
/// (`Some(None)` when that did not parse). A re-registration that leaves the
/// row's status as it was publishes nothing, and the journal drops one that
/// repeats the status it last published: so the re-registrations a daemon
/// sends on each connection publish nothing, after a server restart too.
///
/// The registration writes the row itself rather than through the store's
/// writes, which journal every other session's changes, so without this a
/// daemon following this server would learn of a direct session only at its
/// next resync, while this server's inbox already serves it. Only the
/// journal is written: no event reaches the session's recording, which is
/// its origin's. A failed read only leaves the change to the next resync.
async fn publish_lifecycle(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    previous: Option<Option<SessionStatus>>,
) {
    let Some(journal) = state.session_store.session_lifecycle() else {
        return;
    };
    // Direct sessions are served by single-user servers only, which also
    // serve the sessions recorded without a tenant.
    match state
        .session_store
        .get_session_for_tenant(session_id, tenant.org_id().as_str(), true)
        .await
    {
        // The team scope is left to the feed, which asks the store.
        Ok(Some(internal)) => match &previous {
            None => journal.internal_session_created(&internal, None),
            // Not even handed to the journal: one it records as published
            // would make it drop the creation of a registration racing this
            // one that has not published yet.
            Some(Some(previous)) if *previous == internal.session.status => {}
            Some(previous) => journal.internal_session_updated(&internal, previous.as_ref(), None),
        },
        Ok(None) => {}
        Err(error) => warn!(
            session_id = %loggable_id(session_id),
            error = %format!("{error:#}"),
            "could not publish a direct session's lifecycle change; a resync will list it"
        ),
    }
}

/// The answer of a registration, with the handle this server gave the
/// session (`specs/Session-Handles.md` SH-AREQ5), which the daemon adopts.
async fn registered(
    state: &AppState,
    tenant: &TenantContext,
    status: StatusCode,
    session_id: &str,
    origin: &str,
) -> Result<Response, Response> {
    let handle = crate::session_handles::handle_views(&state.db, tenant, &[session_id])
        .await
        .map_err(internal)?
        .remove(session_id);
    Ok((
        status,
        Json(DirectSessionRegistered {
            session_id: session_id.to_string(),
            origin: origin.to_string(),
            handle,
        }),
    )
        .into_response())
}

/// Apply a re-registration: the origin's status, times and identity (agent
/// version and model, host, description) are authoritative for its session.
async fn update_registered(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    origin: &str,
    registration: &DirectSessionRegistration,
) -> Result<Option<SessionStatus>, Response> {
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
    // A name other than the one the session holds here: the session was
    // renamed on its machine (`specs/Session-Handles.md` SH-AREQ8), and the
    // hub follows when the name is free here. Applied before the status, so
    // a rename that reaches the hub only with the session's last
    // registration is still applied while the session is live.
    let renamed = match registration.name.as_deref().map(SessionName::parse) {
        Some(Ok(name)) if crate::session_handles::serves_handles(&state.db) => {
            crate::session_handles::follow_registered_name(tx.as_mut(), org_id, session_id, &name)
                .await
                .map_err(internal)?
        }
        _ => None,
    };
    tx.commit().await.map_err(|e| internal(e.into()))?;
    if let Some(binding) = &renamed {
        crate::session_handles::announce_rename(state, session_id, binding);
        info!(
            target: "ah_audit",
            event = "direct_session_renamed",
            session_id = %loggable_id(session_id),
            origin_device_id = %origin,
            "a registered session took the name its machine renamed it to"
        );
    }
    crate::ingest_facts::invalidate(state, session_id);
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
    let store = ah_local_db::SessionStore::for_database(&state.db, tenant);
    // The identity, through the row's own columns as well: neither write
    // records an event.
    let stored = store.get(session_id).await.map_err(internal)?;
    if let Some(config) = agent_config(
        registration,
        stored.as_ref().and_then(|record| record.agent_config.as_deref()),
    ) {
        store.update_agent_config(session_id, &config).await.map_err(internal)?;
    }
    store
        .update_runtime_config(session_id, &runtime_config(registration))
        .await
        .map_err(internal)?;
    // The start is the first registration's, never rewritten, except an
    // epoch start, which is none: a daemon registered it when an event
    // without a time of its own read as 1970-01-01. The first registration
    // that knows the start replaces it.
    if let Some(started_at) = registration
        .started_at
        .filter(|at| *at != chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
    {
        let replaced = store
            .replace_epoch_started_at(session_id, &started_at.to_rfc3339())
            .await
            .map_err(internal)?;
        // Outside the journal, as the row write is: the roster's copy is
        // told here, or the active list keeps the epoch.
        if replaced {
            if let Some(topics) = state.session_store.active_sessions() {
                crate::roster::started_at_changed(&topics, session_id, started_at);
            }
        }
    }
    store
        .update_status(session_id, &status, ended_at.as_deref())
        .await
        .map_err(internal)?;
    // The session's persisted wait state, re-projected for the status the
    // registration wrote without an event (`crate::wait_state`). Logged, not
    // refused: the row is then stale until the session's next relevant event
    // or the backfill. A multi-tenant server keeps no rows yet.
    if crate::wait_state::kept_on(&state.config) {
        if let Err(error) = crate::wait_state::set_status_now(
            state.db.pool(),
            session_id,
            stored_status(&registration.status),
        )
        .await
        {
            warn!(session_id = %loggable_id(session_id), "re-projecting the wait state failed: {error:#}");
        }
    }
    // Logged once every write succeeded, so the log never reports an update
    // the answer then refused.
    log_re_registration(session_id, origin, registration, stored.as_ref(), &status);
    // The session ended on its origin: release the writer its uploads were
    // appended through (Auto-Daemonization.md § "Event writer lifetime"). A
    // later upload reopens it.
    if registration.status.is_terminal() {
        if let Some(writers) = state.ahr_event_writers.as_ref() {
            writers.finalize_session(session_id);
        }
    }
    // The status the row held before, for the lifecycle journal.
    Ok(stored.and_then(|record| SessionStatus::from_wire_str(&record.status)))
}

/// Log a re-registration against what the hub held before it
/// (`specs/Fleet-Observability.md` § 3.3): INFO when the status, host, agent
/// or daemon changed, DEBUG when nothing did (a daemon re-registers every session
/// on each new connection), and a WARN when a host the hub knew is erased,
/// because `runtime_config` rebuilds the workspace from this registration
/// alone.
fn log_re_registration(
    session_id: &str,
    origin: &str,
    registration: &DirectSessionRegistration,
    stored: Option<&SessionRecord>,
    status: &str,
) {
    let previous_status = stored.map_or(NOT_REPORTED, |record| record.status.as_str());
    let previous_host = stored.and_then(|record| stored_host(record.runtime_config.as_deref()));
    let host = registration.host.as_deref();
    if let (Some(previous_host), None) = (previous_host.as_deref(), host) {
        warn!(
            target: "ah_audit",
            event = "direct_session_host_dropped",
            session_id = %loggable_id(session_id),
            origin_device_id = %origin,
            previous_host = %previous_host,
            "a re-registration names no host, so the hub's record of the session loses the one it had"
        );
    }
    // Compared as the agent the server knows by name, so `claude-code` and
    // `claude` are one agent, as `agent_config` stores them.
    let previous_agent = stored
        .and_then(|record| record.agent_config.as_deref())
        .and_then(|raw| serde_json::from_str::<ah_domain_types::AgentChoice>(raw).ok())
        .map(|choice| choice.agent.software);
    let agent = registration
        .agent
        .as_deref()
        .and_then(ah_domain_types::AgentSoftware::from_str_flexible);
    let agent_changed = agent.is_some() && agent != previous_agent;
    // The daemon now sending, against the one that registered it last: a
    // change is a hand-over to another daemon or build of the machine. A
    // record stored before the hub kept the daemon names none, which is not
    // known to differ, so a hub upgrade does not log every session as changed.
    let previous_origin = stored.and_then(|record| stored_origin(record.runtime_config.as_deref()));
    let daemon = &registration.daemon;
    let daemon_changed =
        previous_origin.as_ref().is_some_and(|previous| previous.daemon != *daemon);
    let previous_daemon = previous_origin.map(|origin| origin.daemon).unwrap_or_default();
    let changed = previous_status != status
        || previous_host.as_deref() != host
        || agent_changed
        || daemon_changed;
    let host = host.unwrap_or(NOT_REPORTED);
    let previous_host = previous_host.as_deref().unwrap_or(NOT_REPORTED);
    let named = |agent: Option<ah_domain_types::AgentSoftware>| {
        agent.map_or_else(|| NOT_REPORTED.to_string(), |agent| agent.to_string())
    };
    let (agent, previous_agent) = (named(agent), named(previous_agent));
    if changed {
        info!(
            target: "ah_audit",
            event = "direct_session_updated",
            session_id = %loggable_id(session_id),
            origin_device_id = %origin,
            status = %status,
            previous_status = %previous_status,
            host = %host,
            previous_host = %previous_host,
            agent = %agent,
            previous_agent = %previous_agent,
            daemon_version = %daemon_field(&daemon.version),
            previous_daemon_version = %daemon_field(&previous_daemon.version),
            daemon_commit = %daemon_field(&daemon.commit),
            previous_daemon_commit = %daemon_field(&previous_daemon.commit),
            daemon_instance = %daemon_field(&daemon.instance),
            previous_daemon_instance = %daemon_field(&previous_daemon.instance),
            "a direct session's origin updated it"
        );
    } else {
        debug!(
            target: "ah_audit",
            event = "direct_session_updated",
            session_id = %loggable_id(session_id),
            origin_device_id = %origin,
            status = %status,
            previous_status = %previous_status,
            host = %host,
            previous_host = %previous_host,
            agent = %agent,
            previous_agent = %previous_agent,
            daemon_version = %daemon_field(&daemon.version),
            previous_daemon_version = %daemon_field(&previous_daemon.version),
            daemon_commit = %daemon_field(&daemon.commit),
            previous_daemon_commit = %daemon_field(&previous_daemon.commit),
            daemon_instance = %daemon_field(&daemon.instance),
            previous_daemon_instance = %daemon_field(&previous_daemon.instance),
            "a direct session's origin registered it again, unchanged"
        );
    }
}

/// Logs the end of a daemon's reverse stream, whichever way it ends (the
/// daemon went away, or a newer stream of the same origin replaced it): the
/// value is held by the stream's state and dropped with it.
struct ChannelLifetime {
    origin: String,
    generation: u64,
    opened: std::time::Instant,
}

impl Drop for ChannelLifetime {
    fn drop(&mut self) {
        info!(
            component = "daemon-channel",
            event = "daemon_channel_closed",
            origin_device_id = %self.origin,
            generation = self.generation,
            lived_ms = u64::try_from(self.opened.elapsed().as_millis()).unwrap_or(u64::MAX),
            "a local daemon's reverse stream ended"
        );
    }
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
    let generation = opened.guard.generation();
    // Every deletion this origin has not acknowledged goes down the new
    // stream (decision 6); the stream is registered first, so a deletion
    // made meanwhile is sent at least once.
    crate::session_deletion::tell_the_origin_what_it_missed(&state, &org_id, &origin, generation)
        .await;
    // And the standing entry of every responsibility whose holder it
    // registered here: a digest published or acknowledged while it was away
    // (Agent-Notification-Channel.md ANC-AREQ3).
    crate::responsibility_feed::tell_the_holders_on(&state, &org_id, &origin);
    info!(
        component = "daemon-channel",
        event = "daemon_channel_opened",
        origin_device_id = %origin,
        generation,
        "a local daemon opened its reverse stream"
    );
    let guard = (
        opened.guard,
        ChannelLifetime {
            generation,
            origin,
            opened: std::time::Instant::now(),
        },
    );
    // First, which hub this is: a daemon that reaches this hub by two
    // addresses then holds one stream, not two that evict each other.
    let hello = Event::default()
        .event(DAEMON_CHANNEL_HELLO_EVENT)
        .json_data(DaemonChannelHello {
            hub_id: crate::daemon_channel::hub_instance_id().to_string(),
            generation,
        })
        .unwrap_or_else(|_| Event::default().comment("unencodable hello"));
    let requests = futures::stream::unfold(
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
    let stream =
        futures::stream::once(std::future::ready(Ok::<Event, Infallible>(hello))).chain(requests);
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
        // FHA-M9 (G2): the attachment awaiting this answer may be on another
        // replica; the answer streams there, with the device it came from,
        // for as long as the attachment lasts.
        if let Some(node) = state.daemon_channels.answer_belongs_to_peer(&request_id) {
            return match state
                .daemon_channels
                .forward_attach_answer(&node, &org_id, &origin, &request_id, body)
                .await
            {
                Ok(true) => Ok(StatusCode::OK.into_response()),
                Ok(false) => Err(StatusCode::NOT_FOUND.into_response()),
                Err(error) => Err(origin_unreachable_response(&error)),
            };
        }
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
    // FHA-M9 (G2): on a hub of several replicas the answer may reach a replica
    // other than the one awaiting it. The id names that replica, and the
    // answer goes there with the device this request authenticated as; that
    // replica accepts it only from the device the request was sent to.
    if let Some(node) = state.daemon_channels.answer_belongs_to_peer(&request_id) {
        return match state
            .daemon_channels
            .forward_answer(&node, &org_id, &origin, &request_id, answer)
            .await
        {
            Ok(true) => Ok(StatusCode::OK.into_response()),
            Ok(false) => Err(StatusCode::NOT_FOUND.into_response()),
            Err(error) => Err(origin_unreachable_response(&error)),
        };
    }
    if !state.daemon_channels.answer_json(&org_id, &origin, &request_id, answer) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(StatusCode::OK.into_response())
}

/// `POST /api/v1/daemon-channel/prompt-status`: a session's origin reports
/// that a prompt this server relayed to it got further into the agent since
/// it answered (`specs/REST-Service/API.md` § Send Prompt to Existing
/// Session, "A direct session"). Accepted only from the machine that
/// registered the session, for a direct session; republished on the
/// session's event stream as a `prompt_delivery`.
pub async fn daemon_channel_prompt_status(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(push): Json<ah_rest_api_contract::PromptStatusPush>,
) -> Result<Response, Response> {
    single_user_only(&state)?;
    origin_header(&headers)?;
    if !matches!(push.prompt_status.as_str(), "delivered" | "processed") {
        return Err(ServerError::BadRequest(format!(
            "promptStatus must be delivered or processed, not {:?}",
            push.prompt_status
        ))
        .into_response());
    }
    if push.operation_id.is_empty()
        || push.operation_id.len() > 256
        || push.operation_id.chars().any(char::is_control)
    {
        return Err(ServerError::BadRequest("malformed operationId".to_string()).into_response());
    }
    let row = direct_session(&state, &tenant_ctx, &push.session_id)
        .await
        .map_err(IntoResponse::into_response)?;
    let Some(row) = row else {
        return Err(StatusCode::NOT_FOUND.into_response());
    };
    require_named_origin(
        Some(row.origin_device_id.as_str()),
        &push.session_id,
        &headers,
    )
    .map_err(|refusal| *refusal)?;
    state.daemon_channels.publish_prompt_status(
        tenant_ctx.org_id().as_str(),
        &push.session_id,
        &push.operation_id,
        &push.prompt_status,
    );
    Ok(Json(json!({})).into_response())
}

/// The `503 origin_unreachable` (or no-answer) refusal of a request for a
/// direct session whose machine cannot be reached.
pub fn origin_unreachable_response(error: &crate::daemon_channel::ChannelError) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "code": origin_error_code(error), "message": error.to_string() })),
    )
        .into_response()
}

/// The `code` of the `503` a request relayed to a direct session's origin is
/// answered when the origin could not be asked or did not answer.
pub fn origin_error_code(error: &crate::daemon_channel::ChannelError) -> &'static str {
    match error {
        crate::daemon_channel::ChannelError::OriginUnreachable => "origin_unreachable",
        crate::daemon_channel::ChannelError::NoAnswer => "origin_no_answer",
        crate::daemon_channel::ChannelError::Malformed(_) => "origin_malformed_answer",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("ah-rest-server crate must be inside the workspace");
        let dir = workspace_root.join("target").join("test-logs").join("ah-rest-direct-sessions");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    fn hint(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    fn registration() -> DirectSessionRegistration {
        DirectSessionRegistration {
            agent: Some("claude".to_string()),
            agent_version: Some("1.2.3".to_string()),
            host: Some("build-07".to_string()),
            description: Some("nightly flaky-test triage".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        }
    }

    /// The API session a registration becomes names the host, the version
    /// and the description, reports the model as not reported (empty), and
    /// presents none of the placeholders the read-back used to fill the
    /// withheld workspace and prompt with.
    /// HHP-M4: a registered direct session's row withholds fields, which is
    /// how the store knows to number its topic by the uploading daemon
    /// (`models::topic_numbering`).
    #[test]
    fn a_direct_sessions_topic_is_numbered_by_its_producer() {
        let record = session_record("s-direct", &registration());
        let session =
            crate::models::DatabaseSessionStore::record_to_internal_session(record, None).session;
        assert_eq!(
            crate::models::topic_numbering(&session),
            crate::active_session::Numbering::Producer
        );
    }

    #[test]
    fn a_direct_sessions_view_identifies_it_without_placeholders() {
        let log = write_test_log(
            "direct-session-view",
            "verifies a registered direct session reads back with its host, agent version and \
             description, the withheld fields listed, and no /tmp/workspace, in_place or \
             Unknown task placeholder\n",
        );
        let record = session_record("s-direct", &registration());
        let session =
            crate::models::DatabaseSessionStore::record_to_internal_session(record, None).session;
        assert_eq!(
            session.workspace.host.as_deref(),
            Some("build-07"),
            "{}",
            hint(&log)
        );
        assert_eq!(
            session.description.as_deref(),
            Some("nightly flaky-test triage"),
            "{}",
            hint(&log)
        );
        assert_eq!(session.agent.agent.version, "1.2.3", "{}", hint(&log));
        assert_eq!(
            session.agent.model,
            "",
            "an unreported model is empty; {}",
            hint(&log)
        );
        assert_eq!(session.task.prompt, "", "{}", hint(&log));
        assert_eq!(session.workspace.mount_path, "", "{}", hint(&log));
        assert_eq!(session.workspace.snapshot_provider, "", "{}", hint(&log));
        for field in [
            ah_rest_api_contract::SESSION_WITHHELD_WORKSPACE,
            ah_rest_api_contract::SESSION_WITHHELD_PROMPT,
            ah_rest_api_contract::SESSION_WITHHELD_VCS,
        ] {
            assert!(session.withholds(field), "{field}; {}", hint(&log));
        }
        let text = serde_json::to_string(&session).expect("serialize");
        for placeholder in ["/tmp/workspace", "Unknown task", "in_place", "unknown"] {
            assert!(
                !text.contains(placeholder),
                "{placeholder}: {text}; {}",
                hint(&log)
            );
        }
    }

    /// A re-registration that knows less keeps what an earlier one reported;
    /// one that knows a new value replaces it; a stored stand-in is not kept.
    #[test]
    fn a_re_registration_keeps_reported_agent_details() {
        let log = write_test_log(
            "direct-session-agent-config",
            "verifies the stored agent configuration of a re-registered direct session\n",
        );
        let read = |raw: Option<String>| -> ah_domain_types::AgentChoice {
            serde_json::from_str(&raw.expect("a known agent")).expect("agent config")
        };
        let first = DirectSessionRegistration {
            model: Some("opus".to_string()),
            ..registration()
        };
        let stored = agent_config(&first, None);
        let less = DirectSessionRegistration {
            agent_version: None,
            model: None,
            ..registration()
        };
        let kept = read(agent_config(&less, stored.as_deref()));
        assert_eq!(kept.agent.version, "1.2.3", "{}", hint(&log));
        assert_eq!(kept.model, "opus", "{}", hint(&log));
        let newer = DirectSessionRegistration {
            model: Some("sonnet".to_string()),
            ..registration()
        };
        assert_eq!(
            read(agent_config(&newer, stored.as_deref())).model,
            "sonnet",
            "{}",
            hint(&log)
        );
        let legacy = r#"{"agent":{"software":"claude","version":"unknown"},"model":"","count":1}"#;
        assert_eq!(
            read(agent_config(&less, Some(legacy))).agent.version,
            "",
            "{}",
            hint(&log)
        );
        assert_eq!(
            agent_config(
                &DirectSessionRegistration {
                    agent: Some("not-an-agent".to_string()),
                    ..registration()
                },
                None
            ),
            None,
            "{}",
            hint(&log)
        );
    }

    /// The `origin` read back from a stored record is re-validated: a value
    /// edited in the database that breaks the registration rules is not shown,
    /// a record without one has none, and `{}` is an origin that named nothing.
    #[test]
    fn a_stored_origin_is_shown_only_when_it_still_validates() {
        let stored = |origin: serde_json::Value| {
            Some(json!({"workspace": {"host": "build-07"}, "origin": origin}).to_string())
        };
        let kept = stored_origin(
            stored(json!({"daemonVersion": "0.6.16", "daemonInstance": "primary"})).as_deref(),
        )
        .expect("a valid origin is shown");
        assert_eq!(kept.daemon.version.as_deref(), Some("0.6.16"));
        assert_eq!(
            stored_origin(stored(json!({})).as_deref()),
            Some(DirectSessionOrigin::default())
        );
        assert_eq!(
            stored_origin(stored(json!({"daemonInstance": "/home/someone/ws"})).as_deref()),
            None
        );
        assert_eq!(
            stored_origin(stored(json!({"daemonVersion": "1\u{1b}[2J"})).as_deref()),
            None
        );
        assert_eq!(
            stored_origin(Some(json!({"workspace": {}}).to_string()).as_deref()),
            None
        );
        assert_eq!(stored_origin(None), None);
    }
}
