// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/import`: register an agent-native session,
//! converted to AHR on the host that holds it, as an *imported* session
//! (`specs/Fleet-Session-Archive.md` §3; milestone FSA4).
//!
//! The registration creates or finds the session; the recording itself is
//! uploaded through the standard `recording/append` and `recording/finalize`
//! routes ([`crate::handlers::recording`]), with no storage of its own.
//!
//! * **Creation.** A new key `(origin_node, agent, native_session_id)`,
//!   unique within the tenant, gets a `sessions` row with a terminal status
//!   and no placement (nothing launches it, no executor claims it), its
//!   `task_launch_params` row (the `VcsInfo`), and its `imported_sessions`
//!   row (the provenance), in one signed tenant transaction
//!   ([`ah_local_db::ImportedSessions`]). The same transaction gives the
//!   session the property its recording needs: only its origin node uploads
//!   it, under recording generations (`sessions.recording_generation`,
//!   [`ah_local_db::RecordingGenerations`]; `specs/Fleet-Session-Archive.md`
//!   §3 "Session properties").
//! * **The native-file check.** Re-registering a key compares the stored
//!   `converter_version`, `native_len` and `native_sha256` with the request
//!   and answers an action ([`decide`]): `verify`, `unchanged`, `append`
//!   (stores the new values and reopens a finalized recording) or `reimport`
//!   (truncates the recording, see [`complete_reimport`]). A lower
//!   `converter_version` is refused with `409` and changes nothing.
//! * **Recording generation.** Every response names the recording
//!   generation the upload must carry; a re-import raises it together with
//!   the truncation, and an append together with the grown values, both
//!   under the session's events lock, so the recording routes refuse a
//!   superseded upload ([`crate::handlers::recording`]).
//! * **Identity.** With a `session_import` token
//!   ([`crate::recording_upload_auth`]) the origin node is the token's
//!   executor and the owner its SVID's owner. On a single-user server an API
//!   key (or any credential the server accepts) may register too: the origin
//!   node is then derived from the request's device id exactly as
//!   self-enrollment derives an executor id
//!   ([`super::executor_enrollment::device_scoped_executor_id`]), so it is the
//!   same origin node the machine's federated hits carry, and the owner is the
//!   request's user (the API key's, else the deployment owner). A
//!   multi-tenant server accepts only the token.
//! * **Links.** Sub-agent, fork and continuation links named by native ids
//!   are resolved to `parent_session_ids` / `continues_from` whichever end
//!   registers first ([`ah_local_db::ImportedSessions::resolve_links`]). A
//!   parent Agent Harbor recorded, which is never imported, is named by its
//!   session id instead (`parent_session_id`), and linked when it is one of the
//!   tenant's sessions ([`link_recorded_parent`]).
//!
//! `POST /api/v1/sessions/import/held` ([`held_sessions`]) answers, read-only,
//! which of the caller's own keys the server holds and with which native-file
//! values and upload state (Fleet-Session-Archive.md §3, "Which of a host's
//! sessions the server holds"; HSS1). It derives the origin node as the
//! registration does, reads only `imported_sessions` (with the session row's
//! recording generation) and the recording index, each by its key, and never
//! a recording or the session's events, so its cost is a bounded number of
//! point lookups whatever the archive holds.

use crate::ahr_events::SessionEventsGuard;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::recording_upload_auth::{RecordingUploadAuthorization, RecordingUploadScope};
use crate::state::AppState;
use ah_local_db::{
    ImportKey, ImportProvenanceFields, ImportedSessionRecord, ImportedSessions, NativeFileState,
    NewImportedSession, RecordingGenerations, RecordingsIndexStore, SessionRecord, SessionStore,
    TaskLaunchParamsRecord, TaskLaunchParamsStore, TenantContext,
};
use ah_rest_api_contract::{
    SESSION_IMPORT_HELD_MAX_KEYS, SessionImportAction, SessionImportHeld, SessionImportHeldRequest,
    SessionImportHeldResponse, SessionImportRequest, SessionImportResponse, redact_remote_url,
};
use axum::{
    Extension, Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use tracing::{info, warn};

/// The status of an imported session's row: terminal, so no executor ever
/// claims it and nothing tries to launch it.
const IMPORTED_SESSION_STATUS: &str = "completed";

/// Bounds of the identifiers a registration carries.
const MAX_ID_LEN: usize = 512;
const MAX_TEXT_LEN: usize = 4096;
const MAX_AGENT_LEN: usize = 64;

/// The stored `native_sha256` while a re-import is in progress: the SHA-256 of
/// no input anyone has found, so no registration's prefix matches it, and a
/// registration refuses it as a native hash.
const REIMPORT_PENDING_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// How many times a registration that lost a race to a concurrent one for
/// the same key starts over against the winner's row.
const MAX_ATTEMPTS: usize = 3;

/// What a registration of an existing key does (Fleet-Session-Archive.md §3,
/// "Native-file check").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// A lower `converter_version` than the stored one: refused, nothing
    /// changes, so an older `ah` cannot undo a newer one's re-import.
    Refuse,
    Verify,
    Unchanged,
    Append,
    Reimport,
}

/// The stored native-file values of an existing key, as [`decide`] reads
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stored<'a> {
    pub converter_version: u32,
    pub native_len: u64,
    pub native_sha256: &'a str,
}

/// Decide what re-registering an existing key does.
///
/// | Case                                          | Action      |
/// | --------------------------------------------- | ----------- |
/// | lower `converter_version`                     | refused     |
/// | higher `converter_version`                    | `reimport`  |
/// | no `native_prefix`                            | `verify`    |
/// | prefix matches, `native_len` equal            | `unchanged` |
/// | prefix matches, `native_len` larger           | `append`    |
/// | prefix matches and grew, not prefix-stable    | `reimport`  |
/// | prefix does not match (incl. a shrunk file)   | `reimport`  |
///
/// The prefix matches when its `len` is the stored length and its `sha256`
/// the stored hash. A conversion that is not prefix-stable (a store session,
/// FSA3 `prefix_stable: false`) cannot be appended to: a frame already
/// uploaded may differ from the one the grown session converts to.
pub(crate) fn decide(stored: Stored<'_>, request: &SessionImportRequest) -> Decision {
    use std::cmp::Ordering;
    match request.converter_version.cmp(&stored.converter_version) {
        Ordering::Less => return Decision::Refuse,
        Ordering::Greater => return Decision::Reimport,
        Ordering::Equal => {}
    }
    let Some(prefix) = request.native_prefix.as_ref() else {
        return Decision::Verify;
    };
    let prefix_matches = prefix.len == stored.native_len && prefix.sha256 == stored.native_sha256;
    if !prefix_matches {
        return Decision::Reimport;
    }
    match request.native_len.cmp(&stored.native_len) {
        Ordering::Equal => Decision::Unchanged,
        Ordering::Greater if request.prefix_stable => Decision::Append,
        // Grown but not prefix-stable, or shorter than the prefix that
        // matched (only possible with an inconsistent request): start over.
        _ => Decision::Reimport,
    }
}

/// `POST /api/v1/sessions/import`.
pub async fn import_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    upload_auth: Option<Extension<RecordingUploadAuthorization>>,
    Json(request): Json<SessionImportRequest>,
) -> Result<Json<SessionImportResponse>, Response> {
    if state.config.recordings_dir.is_none() {
        return Err(ServerError::NotImplemented(
            "recordings_dir not configured on this server".into(),
        )
        .into_response());
    }
    let (origin_node, owner_user_id) = import_identity(
        &state,
        &tenant_ctx,
        &principal,
        upload_auth.as_ref().map(|Extension(auth)| auth),
        &request,
    )
    .map_err(IntoResponse::into_response)?;
    validate_request(&request).map_err(IntoResponse::into_response)?;

    let org_id = tenant_ctx.org_id().as_str().to_string();
    let key = ImportKey {
        origin_node: &origin_node,
        agent: &request.agent,
        native_session_id: &request.native_session_id,
    };
    for _ in 0..MAX_ATTEMPTS {
        let existing = {
            let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
            let existing =
                ImportedSessions::by_key(tx.as_mut(), &org_id, key).await.map_err(internal)?;
            tx.commit().await.map_err(|e| internal(e.into()))?;
            existing
        };
        let outcome = match existing {
            None => create(&state, &tenant_ctx, key, owner_user_id.as_deref(), &request).await?,
            Some(row) => Some(reregister(&state, &org_id, row, &request).await?),
        };
        if let Some(response) = outcome {
            link_recorded_parent(&state, &org_id, &response.session_id, &request).await;
            info!(
                target: "ah_audit",
                event = "session_import_registered",
                org_id = %org_id,
                origin_node = %origin_node,
                agent = %request.agent,
                session_id = %response.session_id,
                action = ?response.action,
                "registered an imported session"
            );
            return Ok(Json(response));
        }
    }
    Err(ServerError::Conflict(
        "concurrent registrations of this session kept racing; register it again".to_string(),
    )
    .into_response())
}

/// `POST /api/v1/sessions/import/held`: which of the caller's own import keys
/// the server holds (see the module docs).
///
/// Refuses a batch of more than [`SESSION_IMPORT_HELD_MAX_KEYS`] keys and a
/// malformed key with `400` before anything is read. Every key is one lookup
/// by the unique key of `imported_sessions` in the tenant's transaction, and
/// every held one a lookup of its recording index row by session id, as the
/// registration's own response reads it. Nothing is written.
pub async fn held_sessions(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    upload_auth: Option<Extension<RecordingUploadAuthorization>>,
    Json(request): Json<SessionImportHeldRequest>,
) -> Result<Json<SessionImportHeldResponse>, Response> {
    if request.sessions.len() > SESSION_IMPORT_HELD_MAX_KEYS {
        return Err(ServerError::BadRequest(format!(
            "at most {SESSION_IMPORT_HELD_MAX_KEYS} keys per request, got {}",
            request.sessions.len()
        ))
        .into_response());
    }
    for key in &request.sessions {
        check_agent(&key.agent).map_err(IntoResponse::into_response)?;
        check_id("native_session_id", Some(&key.native_session_id))
            .map_err(IntoResponse::into_response)?;
    }
    let (origin_node, _) = caller_identity(
        &state,
        &tenant_ctx,
        &principal,
        upload_auth.as_ref().map(|Extension(auth)| auth),
        request.device_id.as_deref(),
    )
    .map_err(IntoResponse::into_response)?;
    let org_id = tenant_ctx.org_id().as_str().to_string();

    let rows = {
        let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
        let mut rows = Vec::with_capacity(request.sessions.len());
        for key in &request.sessions {
            let key = ImportKey {
                origin_node: &origin_node,
                agent: &key.agent,
                native_session_id: &key.native_session_id,
            };
            rows.push(ImportedSessions::by_key(tx.as_mut(), &org_id, key).await.map_err(internal)?);
        }
        // Read-only: ending the transaction either way changes nothing.
        tx.commit().await.map_err(|e| internal(e.into()))?;
        rows
    };

    let index = RecordingsIndexStore::new(state.db.pool());
    let mut sessions = Vec::with_capacity(rows.len());
    for (key, row) in request.sessions.into_iter().zip(rows) {
        let Some(row) = row else {
            sessions.push(SessionImportHeld {
                agent: key.agent,
                native_session_id: key.native_session_id,
                held: false,
                session_id: None,
                converter_version: None,
                native_len: None,
                native_sha256: None,
                recording_generation: None,
                acknowledged_seq: None,
                finalized: None,
            });
            continue;
        };
        let recording = index.get(&row.session_id).await.map_err(internal)?;
        sessions.push(SessionImportHeld {
            agent: key.agent,
            native_session_id: key.native_session_id,
            held: true,
            session_id: Some(row.session_id),
            converter_version: Some(u32::try_from(row.converter_version).unwrap_or(u32::MAX)),
            native_len: Some(u64::try_from(row.native_len).unwrap_or_default()),
            native_sha256: Some(row.native_sha256),
            recording_generation: Some(u64::try_from(row.recording_generation).unwrap_or_default()),
            acknowledged_seq: Some(
                recording
                    .as_ref()
                    .map(|index| u64::try_from(index.acknowledged_seq).unwrap_or_default())
                    .unwrap_or(0),
            ),
            finalized: Some(recording.is_some_and(|index| index.finalized)),
        });
    }
    Ok(Json(SessionImportHeldResponse {
        origin_node,
        sessions,
    }))
}

/// The origin node and owner of a registration (see the module docs,
/// "Identity").
fn import_identity(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    upload_auth: Option<&RecordingUploadAuthorization>,
    request: &SessionImportRequest,
) -> Result<(String, Option<String>), ServerError> {
    caller_identity(
        state,
        tenant_ctx,
        principal,
        upload_auth,
        request.device_id.as_deref(),
    )
}

/// The refusal of an owner credential (anything but a `session_import`
/// token) on an import route of a multi-tenant server (see the module docs,
/// "Identity"). The handlers and the routes' rate-limit layer answer it alike.
pub(crate) fn multi_tenant_owner_credential_refusal() -> ServerError {
    ServerError::Forbidden(
        "a multi-tenant server registers imported sessions only with the importing \
         executor's session_import token"
            .to_string(),
    )
}

/// The origin node and owner of the caller of an import route: the
/// registration and the held lookup derive them alike (see the module docs,
/// "Identity"), so a host's lookup names exactly the keys its registrations
/// created.
fn caller_identity(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    upload_auth: Option<&RecordingUploadAuthorization>,
    device_id: Option<&str>,
) -> Result<(String, Option<String>), ServerError> {
    if let Some(RecordingUploadAuthorization(claims)) = upload_auth {
        return match claims.scope_kind() {
            Some(RecordingUploadScope::SessionImport) => {
                Ok((claims.executor_id.clone(), claims.owner_user_id.clone()))
            }
            _ => Err(ServerError::Forbidden(
                "a recording-upload token cannot register an imported session".to_string(),
            )),
        };
    }
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        // The routes' rate-limit layer refuses these requests first, with
        // this same answer (`crate::middleware::session_import_rate_limit`);
        // the handler keeps the check so the identity never rests on a layer.
        return Err(multi_tenant_owner_credential_refusal());
    }
    let device_id = device_id.map(str::trim).unwrap_or_default();
    if device_id.is_empty() {
        return Err(ServerError::BadRequest(
            "device_id is required when the registration is not authenticated with a \
             session_import token"
                .to_string(),
        ));
    }
    let device_id = ah_device_id::DeviceId::parse(device_id)
        .map_err(|_| ServerError::BadRequest("device_id is not a device id".to_string()))?;
    let origin_node = super::executor_enrollment::device_scoped_executor_id(
        tenant_ctx.org_id().as_str(),
        &device_id,
    );
    Ok((origin_node, principal.user_id.clone()))
}

/// Link the registered session `session_id` to the session Agent Harbor
/// recorded that the request names as its parent (`parent_session_id`,
/// Fleet-Session-Archive.md §3, "Sub-agents and forks"), when that session is
/// one of the tenant's; it replaces a link `resolve_links` made.
///
/// Never fails the registration: a parent the tenant does not hold (the
/// recording never reached this server, or it is another tenant's) leaves the
/// session without that link, and that and a database error are logged.
async fn link_recorded_parent(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    request: &SessionImportRequest,
) {
    let Some(parent) = request.parent_session_id.as_deref() else {
        return;
    };
    let linked = async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        let linked =
            ImportedSessions::link_to_session(tx.as_mut(), org_id, session_id, parent).await?;
        tx.commit().await.map_err(ah_local_db::Error::from)?;
        Ok::<_, ah_local_db::Error>(linked)
    }
    .await;
    match linked {
        Ok(true) => {}
        Ok(false) => warn!(
            org_id = %org_id,
            session_id = %session_id,
            parent_session_id = %parent,
            "imported session names a recorded parent this tenant does not hold; \
             registered without that link"
        ),
        Err(error) => warn!(
            org_id = %org_id,
            session_id = %session_id,
            parent_session_id = %parent,
            error = %error,
            "could not link an imported session to its recorded parent"
        ),
    }
}

fn validate_request(request: &SessionImportRequest) -> Result<(), ServerError> {
    let bad = |message: String| Err(ServerError::BadRequest(message));
    check_agent(&request.agent)?;
    check_id("native_session_id", Some(&request.native_session_id))?;
    check_id(
        "parent_native_session_id",
        request.parent_native_session_id.as_deref(),
    )?;
    check_id(
        "continued_in_native_session_id",
        request.continued_in_native_session_id.as_deref(),
    )?;
    check_id("parent_session_id", request.parent_session_id.as_deref())?;
    if request.parent_session_id.is_some() && request.parent_native_session_id.is_none() {
        return bad("parent_session_id is given only beside parent_native_session_id".to_string());
    }
    if request.parent_native_session_id.is_some() != request.parent_relation.is_some() {
        return bad(
            "parent_native_session_id and parent_relation are given together or not at all"
                .to_string(),
        );
    }
    for (field, value) in [
        ("origin_host", request.origin_host.as_deref()),
        ("native_path", request.native_path.as_deref()),
        ("agent_version", request.agent_version.as_deref()),
        ("model", request.model.as_deref()),
        ("cwd", request.cwd.as_deref()),
    ] {
        if value.is_some_and(|value| value.len() > MAX_TEXT_LEN) {
            return bad(format!("{field} is longer than {MAX_TEXT_LEN} bytes"));
        }
    }
    if request.converter_version == 0 {
        return bad("converter_version starts at 1".to_string());
    }
    if i64::try_from(request.native_len).is_err() {
        return bad("native_len is too large".to_string());
    }
    if !is_sha256_hex(&request.native_sha256) {
        return bad("native_sha256 must be 64 lowercase hex digits".to_string());
    }
    if let Some(prefix) = request.native_prefix.as_ref() {
        if i64::try_from(prefix.len).is_err() {
            return bad("native_prefix.len is too large".to_string());
        }
        if !is_sha256_hex(&prefix.sha256) {
            return bad("native_prefix.sha256 must be 64 lowercase hex digits".to_string());
        }
        if prefix.len == request.native_len && prefix.sha256 != request.native_sha256 {
            return bad(
                "native_prefix covers every byte but its sha256 differs from native_sha256"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// An agent name as the registration accepts it.
fn check_agent(agent: &str) -> Result<(), ServerError> {
    let agent_ok = !agent.is_empty()
        && agent.len() <= MAX_AGENT_LEN
        && agent.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if agent_ok {
        Ok(())
    } else {
        Err(ServerError::BadRequest(format!(
            "agent must be 1 to {MAX_AGENT_LEN} ASCII letters, digits, '-', '_' or '.'"
        )))
    }
}

fn check_id(field: &str, value: Option<&str>) -> Result<(), ServerError> {
    match value {
        Some(value)
            if value.trim().is_empty()
                || value.len() > MAX_ID_LEN
                || value.chars().any(char::is_control) =>
        {
            Err(ServerError::BadRequest(format!(
                "{field} must be 1 to {MAX_ID_LEN} bytes without control characters"
            )))
        }
        _ => Ok(()),
    }
}

/// A lowercase hex SHA-256 other than [`REIMPORT_PENDING_SHA256`].
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && value != REIMPORT_PENDING_SHA256
}

fn provenance(request: &SessionImportRequest) -> ImportProvenanceFields<'_> {
    ImportProvenanceFields {
        origin_host: request.origin_host.as_deref(),
        native_path: request.native_path.as_deref(),
        agent_version: request.agent_version.as_deref(),
        model: request.model.as_deref(),
        parent_native_session_id: request.parent_native_session_id.as_deref(),
        parent_relation: request.parent_relation.map(|relation| relation.as_str()),
        continued_in_native_session_id: request.continued_in_native_session_id.as_deref(),
    }
}

/// Create the session of a new key. `Ok(None)`: a concurrent registration
/// created it first; the caller starts over against that one.
async fn create(
    state: &AppState,
    tenant_ctx: &TenantContext,
    key: ImportKey<'_>,
    owner_user_id: Option<&str>,
    request: &SessionImportRequest,
) -> Result<Option<SessionImportResponse>, Response> {
    let org_id = tenant_ctx.org_id().as_str();
    let session_id = uuid::Uuid::new_v4().to_string();
    let record = session_record(&session_id, request);
    let vcs = request.vcs.as_ref();
    let launch_params = TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.clone(),
        // An imported session had no Agent Harbor task; its conversation is
        // the recording.
        prompt: String::new(),
        repo_url: vcs.and_then(|vcs| vcs.repo_url.as_deref()).and_then(redact_remote_url),
        branch: vcs.and_then(|vcs| vcs.branch.clone()),
        commit: vcs.and_then(|vcs| vcs.commit.clone()),
        delivery: None,
        instances: None,
        labels: None,
        browser_automation: 0,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    };
    let new = NewImportedSession {
        session_id: &session_id,
        key,
        state: NativeFileState {
            converter_version: i64::from(request.converter_version),
            // Validated to fit.
            native_len: i64::try_from(request.native_len).unwrap_or(i64::MAX),
            native_sha256: &request.native_sha256,
        },
        provenance: provenance(request),
        owner_user_id,
    };

    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    SessionStore::new(state.db.pool(), tenant_ctx)
        .insert_on(tx.as_mut(), &record)
        .await
        .map_err(internal)?;
    TaskLaunchParamsStore::new(state.db.pool(), tenant_ctx)
        .insert_on(tx.as_mut(), &launch_params)
        .await
        .map_err(internal)?;
    if !ImportedSessions::insert(tx.as_mut(), org_id, &new).await.map_err(internal)? {
        // Lost the race for the key: dropping the transaction rolls the
        // session row back.
        return Ok(None);
    }
    let stored = ImportedSessions::get(tx.as_mut(), org_id, &session_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal_message("the imported session vanished in its own transaction"))?;
    ImportedSessions::resolve_links(tx.as_mut(), org_id, &stored)
        .await
        .map_err(internal)?;
    // The new session's persisted wait state, empty and complete: its
    // recording is uploaded after this and advances the row from its first
    // frame (`crate::wait_state`). A multi-tenant server keeps no rows yet.
    if crate::wait_state::kept_on(&state.config) {
        crate::wait_state::create_live_in_tx(
            tx.as_mut(),
            &session_id,
            Some(org_id.to_string()),
            None,
            ah_rest_api_contract::SessionStatus::from_wire_str(&record.status),
        )
        .await
        .map_err(|error| internal_message(&format!("creating the wait-state row: {error:#}")))?;
    }
    tx.commit().await.map_err(|e| internal(e.into()))?;

    // Publish a session lifecycle creation event so any live WorkspaceSidebar
    // subscribed to `/api/v1/session-lifecycle/events` displays the newly
    // imported session immediately without waiting for a poll cycle.
    if let Some(journal) = state.session_store.session_lifecycle() {
        if let Ok(Some(internal)) =
            state.session_store.get_session_for_tenant(&session_id, org_id, true).await
        {
            journal.internal_session_created(&internal, None);
        }
    }

    response(state, &stored, SessionImportAction::Created).await.map(Some)
}

/// The `sessions` row of a new imported session.
fn session_record(session_id: &str, request: &SessionImportRequest) -> SessionRecord {
    let started_at = request.started_at.unwrap_or_else(chrono::Utc::now);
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
        status: IMPORTED_SESSION_STATUS.to_string(),
        log_path: None,
        workspace_path: request.cwd.clone(),
        started_at: started_at.to_rfc3339(),
        ended_at: Some(request.ended_at.unwrap_or(started_at).to_rfc3339()),
        agent_config: agent_config(request),
        runtime_config: None,
        // Resolved by `ImportedSessions::resolve_links` once both ends exist.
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
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// The session's `agent_config`, so the API's `Session.agent` names the
/// agent that wrote it; `None` (the API's default) for an agent the server
/// does not know by that name.
fn agent_config(request: &SessionImportRequest) -> Option<String> {
    let software = ah_domain_types::AgentSoftware::from_str_flexible(&request.agent)?;
    let choice = ah_domain_types::AgentChoice {
        agent: ah_domain_types::AgentSoftwareBuild {
            software,
            version: request.agent_version.clone().unwrap_or_else(|| "unknown".to_string()),
        },
        model: request.model.clone().unwrap_or_default(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    serde_json::to_string(&choice).ok()
}

/// Re-register an existing key: apply [`decide`]'s action.
async fn reregister(
    state: &AppState,
    org_id: &str,
    row: ImportedSessionRecord,
    request: &SessionImportRequest,
) -> Result<SessionImportResponse, Response> {
    let stored = Stored {
        converter_version: u32::try_from(row.converter_version).unwrap_or(u32::MAX),
        native_len: u64::try_from(row.native_len).unwrap_or_default(),
        native_sha256: &row.native_sha256,
    };
    let action = match decide(stored, request) {
        Decision::Refuse => {
            let body = json!({
                "error": "an imported session is never re-imported by an older converter",
                "converter_version": stored.converter_version,
                "received_converter_version": request.converter_version,
            });
            return Err((StatusCode::CONFLICT, Json(body)).into_response());
        }
        Decision::Verify => SessionImportAction::Verify,
        Decision::Unchanged => SessionImportAction::Unchanged,
        Decision::Append => SessionImportAction::Append,
        Decision::Reimport => SessionImportAction::Reimport,
    };
    if matches!(
        action,
        SessionImportAction::Verify | SessionImportAction::Unchanged
    ) {
        return response(state, &row, action).await;
    }

    let expected = NativeFileState {
        converter_version: row.converter_version,
        native_len: row.native_len,
        native_sha256: &row.native_sha256,
    };
    let new = NativeFileState {
        converter_version: i64::from(request.converter_version),
        native_len: i64::try_from(request.native_len).unwrap_or(i64::MAX),
        native_sha256: &request.native_sha256,
    };
    let refreshed = match action {
        SessionImportAction::Reimport => {
            // Claim the re-import first: the stored hash becomes a value no
            // native file has, so a crash before the new values are stored
            // makes the next registration re-import again.
            let pending = NativeFileState {
                native_sha256: REIMPORT_PENDING_SHA256,
                ..expected
            };
            store_native_state(
                state,
                org_id,
                &row.session_id,
                expected,
                pending,
                None,
                AdvanceGeneration::No,
            )
            .await?;
            complete_reimport(
                state,
                org_id,
                &row.session_id,
                pending,
                new,
                provenance(request),
            )
            .await?
        }
        _ => {
            // Append. Reopen before storing the grown values: a crash in
            // between leaves an open recording and the old values, so the
            // next registration appends again. The other order could leave
            // the new values with a recording still finalized, which no
            // later registration would reopen.
            //
            // Both run under the session's events lock, and the store
            // raises the recording generation: a finalize of the earlier
            // upload still in flight either completes before the reopen
            // (which undoes it) or waits and is refused, instead of marking
            // the reopened recording final again with the grown values
            // already stored, which would refuse the new frames and leave no
            // registration that reopens it (Fleet-Session-Archive.md §3,
            // "Recording generation").
            let events_guard = lock_session_events(state, &row.session_id).await?;
            RecordingsIndexStore::new(state.db.pool())
                .reopen(&row.session_id)
                .await
                .map_err(internal)?;
            let stored = store_native_state(
                state,
                org_id,
                &row.session_id,
                expected,
                new,
                Some(provenance(request)),
                AdvanceGeneration::Yes,
            )
            .await?;
            // Committed; the lock is still held (see complete_reimport).
            crate::ingest_facts::generation_changed(state, &row.session_id);
            drop(events_guard);
            stored
        }
    };
    response(state, &refreshed, action).await
}

/// The second half of a re-import claimed with [`REIMPORT_PENDING_SHA256`]:
/// truncate the recording, move it to the next recording generation and store
/// the new native-file values, in one signed tenant transaction.
///
/// The transaction's first statement is the compare-and-set from the
/// placeholder to the new values. It takes the row's write lock and proves
/// that the claim is still in force: two registrations may both hold a claim
/// (the second read the first one's placeholder, which is also what a crash
/// leaves), but only the first to get here finds the placeholder, and the
/// other is answered `409` without touching the recording. Without the check,
/// a registration whose claim was superseded could empty a recording that the
/// winner's client is already uploading. The recording is then emptied while
/// the lock is held, so no registration stores values meanwhile. A crash
/// before the commit rolls the values, the generation and the index reset
/// back to the placeholder, and the next registration re-imports again.
///
/// The session's events lock is taken before the transaction and released
/// after its commit. The recording routes of an imported session hold the
/// same lock from their generation check to their high-water-mark update
/// (`handlers::recording`), so an append either completes before the
/// truncation (and its frames are removed with the old recording) or starts
/// after the commit and sees the new generation, which refuses it unless it
/// names that generation. Both take the lock before any database lock, so
/// the two cannot deadlock.
async fn complete_reimport(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    pending: NativeFileState<'_>,
    new: NativeFileState<'_>,
    provenance: ImportProvenanceFields<'_>,
) -> Result<ImportedSessionRecord, Response> {
    let events_guard = lock_session_events(state, session_id).await?;
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    let claimed = ImportedSessions::update_native_state(
        tx.as_mut(),
        org_id,
        session_id,
        pending,
        new,
        provenance,
    )
    .await
    .map_err(internal)?;
    if !claimed {
        return Err(ServerError::Conflict(
            "another registration of this session re-imported it first; register it again"
                .to_string(),
        )
        .into_response());
    }
    RecordingGenerations::advance(tx.as_mut(), org_id, session_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal_message("the imported session vanished in its own transaction"))?;
    remove_recording_events(state, events_guard.as_ref(), session_id)
        .map_err(IntoResponse::into_response)?;
    RecordingsIndexStore::truncate_on(tx.as_mut(), session_id)
        .await
        .map_err(internal)?;
    // So does the recording summary (Session-Activity-States.md § "Recording
    // summaries are kept as recordings are written"), kept only where
    // sessions are listed from their recordings: the release of the events
    // lock after the commit folds the new recording.
    if crate::handlers::sessions::allow_unscoped_sessions(state) {
        ah_local_db::RecordingSummaries::delete_on(tx.as_mut(), session_id)
            .await
            .map_err(internal)?;
    }
    // So is the session's persisted wait state: its row is deleted in this
    // transaction, so a fold of the old recording cannot write it back, and
    // the recording-summary maintainer builds it again from the new
    // recording's start when it folds it (`crate::wait_state`). A
    // multi-tenant server keeps no rows yet.
    if crate::wait_state::kept_on(&state.config) {
        crate::wait_state::reset_recording_in_tx(tx.as_mut(), session_id)
            .await
            .map_err(|error| {
                internal_message(&format!("resetting the wait-state row: {error:#}"))
            })?;
    }
    // The session index's entry goes with the recording it was built from
    // (Fleet-Session-Archive.md §4): the new upload's finalize, or the next
    // search, indexes the new recording.
    crate::session_index::delete_entry(state, tx.as_mut(), org_id, session_id)
        .await
        .map_err(|error| {
            internal_message(&format!("removing the session's index entry: {error}"))
        })?;
    let refreshed = ImportedSessions::get(tx.as_mut(), org_id, session_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal_message("the imported session vanished in its own transaction"))?;
    ImportedSessions::resolve_links(tx.as_mut(), org_id, &refreshed)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(|e| internal(e.into()))?;
    // After the commit and before the lock is released: an append that read
    // the session's ingest facts earlier finds them stale when it re-checks
    // under this lock (HHP-M5, `crate::ingest_facts`).
    crate::ingest_facts::generation_changed(state, session_id);
    // Released only now: an append waiting for the lock sees the committed
    // generation.
    drop(events_guard);
    Ok(refreshed)
}

/// Take the session's events lock (`AhrEventWriterRegistry::lock_session`)
/// for a registration step that must not interleave with the recording
/// routes; `None` on a server without an event writer, which accepts no
/// append, so nothing races the step there. Taken before any database lock.
async fn lock_session_events(
    state: &AppState,
    session_id: &str,
) -> Result<Option<SessionEventsGuard>, Response> {
    let Some(registry) = state.ahr_event_writers.as_ref() else {
        return Ok(None);
    };
    registry.lock_session(session_id).await.map(Some).map_err(|error| {
        warn!(session_id = %session_id, error = %error, "registration: locking the recording failed");
        ServerError::Internal(format!("locking the recording failed: {error}")).into_response()
    })
}

/// Whether [`store_native_state`] also raises the recording generation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AdvanceGeneration {
    /// The re-import's claim: the generation moves with the truncation, in
    /// [`complete_reimport`].
    No,
    /// An append: the earlier upload's requests are superseded.
    Yes,
}

/// Compare-and-set the native-file values of an imported session, refreshing
/// its provenance and resolving its links when `provenance` is given, raising
/// its recording generation in the same transaction when `advance` says so,
/// and return the stored row. `409` when another registration changed the
/// values first.
async fn store_native_state(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    expected: NativeFileState<'_>,
    new: NativeFileState<'_>,
    provenance: Option<ImportProvenanceFields<'_>>,
    advance: AdvanceGeneration,
) -> Result<ImportedSessionRecord, Response> {
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    let updated = ImportedSessions::update_native_state(
        tx.as_mut(),
        org_id,
        session_id,
        expected,
        new,
        provenance.unwrap_or_default(),
    )
    .await
    .map_err(internal)?;
    if !updated {
        return Err(ServerError::Conflict(
            "another registration of this session changed it first; register it again".to_string(),
        )
        .into_response());
    }
    if advance == AdvanceGeneration::Yes {
        RecordingGenerations::advance(tx.as_mut(), org_id, session_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| {
                internal_message("the imported session vanished in its own transaction")
            })?;
    }
    let refreshed = ImportedSessions::get(tx.as_mut(), org_id, session_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| internal_message("the imported session vanished in its own transaction"))?;
    if provenance.is_some() {
        ImportedSessions::resolve_links(tx.as_mut(), org_id, &refreshed)
            .await
            .map_err(internal)?;
    }
    tx.commit().await.map_err(|e| internal(e.into()))?;
    Ok(refreshed)
}

/// Remove an imported session's `events.ahr` and drop its cached writer, for
/// a full re-upload ([`complete_reimport`], which resets the index row in
/// the same transaction), under the session's events lock `guard` when the
/// server has an event writer. A server without one accepts no append, so
/// nothing races the removal there. A missing file is not an error.
fn remove_recording_events(
    state: &AppState,
    guard: Option<&SessionEventsGuard>,
    session_id: &str,
) -> Result<(), ServerError> {
    match guard {
        Some(guard) => guard.truncate(),
        None => match state.config.recordings_dir.as_ref() {
            Some(dir) => {
                let path = crate::ahr_events::events_ahr_path(dir, session_id);
                match std::fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        Err(anyhow::Error::new(error))
                    }
                    _ => Ok(()),
                }
            }
            None => Ok(()),
        },
    }
    .map_err(|error| truncation_failed(session_id, error))
}

fn truncation_failed(session_id: &str, error: anyhow::Error) -> ServerError {
    warn!(session_id = %session_id, error = %error, "re-import: truncating the recording failed");
    ServerError::Internal(format!("truncating the recording failed: {error}"))
}

async fn response(
    state: &AppState,
    row: &ImportedSessionRecord,
    action: SessionImportAction,
) -> Result<SessionImportResponse, Response> {
    let acknowledged_seq = RecordingsIndexStore::new(state.db.pool())
        .get(&row.session_id)
        .await
        .map_err(internal)?
        .map(|index| u64::try_from(index.acknowledged_seq).unwrap_or_default())
        .unwrap_or(0);
    Ok(SessionImportResponse {
        session_id: row.session_id.clone(),
        action,
        acknowledged_seq,
        converter_version: u32::try_from(row.converter_version).unwrap_or(u32::MAX),
        native_len: u64::try_from(row.native_len).unwrap_or_default(),
        native_sha256: row.native_sha256.clone(),
        origin_node: row.origin_node.clone(),
        recording_generation: u64::try_from(row.recording_generation).unwrap_or_default(),
    })
}

fn internal(error: ah_local_db::Error) -> Response {
    ServerError::Database(error).into_response()
}

fn internal_message(message: &str) -> Response {
    ServerError::Internal(message.to_string()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::NativePrefix;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn request(
        converter_version: u32,
        native_len: u64,
        prefix: Option<(u64, &str)>,
        prefix_stable: bool,
    ) -> SessionImportRequest {
        serde_json::from_value(serde_json::json!({
            "agent": "claude-code",
            "native_session_id": "n",
            "converter_version": converter_version,
            "native_len": native_len,
            "native_sha256": B,
            "native_prefix": prefix.map(|(len, sha256)| NativePrefix { len, sha256: sha256.to_string() }),
            "prefix_stable": prefix_stable,
        }))
        .expect("request")
    }

    /// Every row of Fleet-Session-Archive.md §3's action table, plus the
    /// converter-version and prefix-stability rules.
    #[test]
    #[serial_test::parallel(env)]
    fn decide_follows_the_native_file_check_table() {
        let stored = Stored {
            converter_version: 2,
            native_len: 100,
            native_sha256: A,
        };
        let cases = [
            (request(1, 100, Some((100, A)), true), Decision::Refuse),
            (request(3, 100, Some((100, A)), true), Decision::Reimport),
            (request(3, 100, None, true), Decision::Reimport),
            (request(2, 150, None, true), Decision::Verify),
            (request(2, 100, Some((100, A)), true), Decision::Unchanged),
            (request(2, 150, Some((100, A)), true), Decision::Append),
            (request(2, 150, Some((100, A)), false), Decision::Reimport),
            (request(2, 100, Some((100, A)), false), Decision::Unchanged),
            (request(2, 150, Some((100, B)), true), Decision::Reimport),
            (request(2, 150, Some((90, A)), true), Decision::Reimport),
            (request(2, 60, Some((100, A)), true), Decision::Reimport),
        ];
        for (index, (request, expected)) in cases.iter().enumerate() {
            assert_eq!(decide(stored, request), *expected, "case {index}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn validation_refuses_malformed_registrations() {
        let ok = request(1, 10, None, true);
        assert!(validate_request(&ok).is_ok());
        let mut cases = Vec::new();
        let mut bad = ok.clone();
        bad.agent = "claude code".to_string();
        cases.push(bad);
        let mut bad = ok.clone();
        bad.native_session_id = " ".to_string();
        cases.push(bad);
        let mut bad = ok.clone();
        bad.native_sha256 = A.to_uppercase();
        cases.push(bad);
        let mut bad = ok.clone();
        bad.native_sha256 = REIMPORT_PENDING_SHA256.to_string();
        cases.push(bad);
        let mut bad = ok.clone();
        bad.converter_version = 0;
        cases.push(bad);
        let mut bad = ok.clone();
        bad.native_len = u64::MAX;
        cases.push(bad);
        let mut bad = ok.clone();
        bad.parent_native_session_id = Some("p".to_string());
        cases.push(bad);
        let mut bad = ok.clone();
        bad.native_prefix = Some(NativePrefix {
            len: 10,
            sha256: A.to_string(),
        });
        cases.push(bad);
        for (index, bad) in cases.iter().enumerate() {
            assert!(validate_request(bad).is_err(), "case {index}");
        }
    }
}
