// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive Login Request REST API endpoints (Interactive-Login-Requests M0)
//!
//! A `LoginRequest` is a first-class, top-level durable resource — the
//! login-specific sibling of the feedback request. These endpoints mirror the
//! feedback handlers (`handlers/feedback.rs`), with the difference that a login
//! request is addressable WITHOUT a task or session, so a bare `ah ask` can
//! raise and block on one. The status enum mirrors `FeedbackStatus` with
//! `Answered` replaced by `Completed`.
//!
//! Routes:
//! - POST   /api/v1/login-requests                 - Create login request
//! - POST   /api/v1/tasks/{id}/login-requests      - Create task-linked login request
//! - GET    /api/v1/login-requests                 - List login requests
//! - GET    /api/v1/login-requests/{id}            - Get login request details
//! - POST   /api/v1/login-requests/{id}/transition - Complete/withdraw/expire

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceKind, ViewerContext};
use ah_local_db::{
    CreateLoginRequestParams, LoginRequestFilter, LoginRequestId, LoginRequestRecord,
    LoginRequestStore, LoginStatus as DbLoginStatus, TenantContext,
};
use ah_rest_api_contract::{
    CreateLoginRequest, CreateLoginResponse, LoginRequest as LoginRequestResponse,
    LoginRequestFilterQuery, LoginRequestLinks, LoginRequestListResponse,
    LoginStatus as ContractLoginStatus, LoginSurfaceResponse, LoginSurfaceViewerQuery,
    TransitionLoginRequest, TransitionLoginResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use tracing::warn;

// =============================================================================
// Type conversions between ah_rest_api_contract and ah_local_db
// =============================================================================

/// Convert db `LoginStatus` to contract `LoginStatus`.
fn db_to_contract_status(s: &DbLoginStatus) -> ContractLoginStatus {
    match s {
        DbLoginStatus::Pending => ContractLoginStatus::Pending,
        DbLoginStatus::Completed => ContractLoginStatus::Completed,
        DbLoginStatus::Expired => ContractLoginStatus::Expired,
        DbLoginStatus::Withdrawn => ContractLoginStatus::Withdrawn,
    }
}

/// Convert contract `LoginStatus` to db `LoginStatus`.
fn contract_to_db_status(s: &ContractLoginStatus) -> DbLoginStatus {
    match s {
        ContractLoginStatus::Pending => DbLoginStatus::Pending,
        ContractLoginStatus::Completed => DbLoginStatus::Completed,
        ContractLoginStatus::Expired => DbLoginStatus::Expired,
        ContractLoginStatus::Withdrawn => DbLoginStatus::Withdrawn,
    }
}

// =============================================================================
// Helpers
// =============================================================================

/// Build the resource links for a login request.
fn build_login_links(id: &str) -> LoginRequestLinks {
    let base = format!("/api/v1/login-requests/{id}");
    LoginRequestLinks {
        self_link: base.clone(),
        transition: format!("{base}/transition"),
    }
}

/// Convert a `LoginRequestRecord` into a contract `LoginRequest` response.
fn record_to_response(record: &LoginRequestRecord) -> LoginRequestResponse {
    let id_str = record.id.0.to_string();
    let links = build_login_links(&id_str);
    LoginRequestResponse {
        id: id_str,
        provider: record.provider.clone(),
        status: db_to_contract_status(&record.status),
        task_id: record.task_id.clone(),
        session_id: record.session_id.clone(),
        owner: record.owner.clone(),
        surface: record.surface.clone(),
        profile_path: record.profile_path.clone(),
        created_at: record.created_at.clone(),
        completed_at: record.completed_at.clone(),
        expires_at: record.expires_at.clone(),
        links,
    }
}

/// Parse a login request ID string into a `LoginRequestId`.
fn parse_login_id(login_id: &str) -> ServerResult<LoginRequestId> {
    login_id
        .parse::<i64>()
        .map(LoginRequestId)
        .map_err(|_| ServerError::BadRequest(format!("Invalid login request ID: '{login_id}'")))
}

/// Shared create path for both the top-level and task-linked create endpoints.
async fn create_login_request_inner(
    tenant_ctx: &TenantContext,
    state: &AppState,
    request: CreateLoginRequest,
) -> ServerResult<CreateLoginResponse> {
    request.validate_contract().map_err(ServerError::BadRequest)?;

    let params = CreateLoginRequestParams {
        provider: request.provider.clone(),
        task_id: request.task_id.clone(),
        session_id: request.session_id.clone(),
        // Per-request authorization (Interactive-Login-Requests M5, normative
        // decision 4 / §Per-request authorization): the request `owner` is bound
        // to the **authenticated principal** that raised it — the tenant resolved
        // by the tenant middleware — not an opaque client-supplied string. The
        // request-scoped `/novnc/{id}/…` proxy later enforces this exact identity
        // against the caller's authenticated tenant, so one tenant's login
        // surface is never reachable by another. The surface descriptor itself is
        // attached viewer-centrically when the Inbox item is opened (the
        // `/login-requests/{id}/surface` endpoint), not at raise time.
        owner: Some(tenant_ctx.org_id().as_str().to_string()),
        surface: None,
        profile_path: request.profile_path.clone(),
        expires_at: request.expires_at.clone(),
    };

    let store = LoginRequestStore::new(state.db.as_ref(), tenant_ctx);
    let record = store.create(&params).await?;

    // Close the raise → provision loop (Credential-Automation M6): on a freshly
    // created Pending request, optionally spawn the interactive login surface so
    // the request-scoped `/novnc/{id}/` RemoteView the WebUI embeds actually has a
    // live wayvnc/Chromium upstream (otherwise the proxy 503s until an operator
    // runs `ah desktop login-session` by hand). Opt-in via `AH_LOGIN_AUTO_PROVISION`
    // (default OFF, so existing behavior and tests are unchanged); best-effort, so
    // a spawn failure never affects the create — the surface can still be
    // provisioned out-of-band.
    if matches!(record.status, DbLoginStatus::Pending) {
        maybe_auto_provision_login_surface(&record, tenant_ctx.org_id().as_str());
    }

    let id_str = record.id.0.to_string();
    Ok(CreateLoginResponse {
        id: id_str.clone(),
        provider: record.provider,
        status: db_to_contract_status(&record.status),
        links: build_login_links(&id_str),
    })
}

/// Build the `ah desktop login-session` argument vector that provisions the
/// interactive login surface for `request_id`, keyed so the request-scoped
/// `/novnc/{request_id}/…` proxy resolves its wayvnc/noVNC upstream and the
/// `--owner` matches the request's authenticated tenant (the proxy's caller
/// check). Pure (no I/O) so the raise → provision contract is unit-tested
/// directly without spawning a desktop.
pub(crate) fn build_login_session_args(
    request_id: &str,
    owner: &str,
    provider: &str,
    browser: &str,
) -> Vec<String> {
    vec![
        "desktop".to_string(),
        "login-session".to_string(),
        "--request-id".to_string(),
        request_id.to_string(),
        "--owner".to_string(),
        owner.to_string(),
        "--service".to_string(),
        provider.to_string(),
        "--browser".to_string(),
        browser.to_string(),
    ]
}

/// Best-effort, opt-in auto-provision of the interactive login surface for a
/// freshly-raised Pending request (see the call site in
/// [`create_login_request_inner`]).
///
/// Gated on `AH_LOGIN_AUTO_PROVISION=1`; the browser engine defaults to
/// `real-chromium` (overridable via `AH_LOGIN_AUTO_PROVISION_BROWSER`) since an
/// interactive provider login needs a real, non-Electron Chromium. The child is
/// the same `ah` binary running this server (`current_exe`), detached to outlive
/// the request — it holds the surface until the login completes, then tears it
/// down itself. Every failure is logged and swallowed.
fn maybe_auto_provision_login_surface(record: &LoginRequestRecord, owner: &str) {
    if std::env::var("AH_LOGIN_AUTO_PROVISION").ok().as_deref() != Some("1") {
        return;
    }
    let browser = std::env::var("AH_LOGIN_AUTO_PROVISION_BROWSER")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "real-chromium".to_string());
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            warn!(error = %err, "auto-provision: cannot resolve the ah binary path");
            return;
        }
    };
    let login_id = record.id.0;
    let args = build_login_session_args(&login_id.to_string(), owner, &record.provider, &browser);
    match tokio::process::Command::new(&exe).args(&args).spawn() {
        Ok(child) => {
            // Detach: the login-session outlives this request and reaps itself on
            // completion. We deliberately do not await the child here.
            drop(child);
            tracing::info!(
                login_id = %login_id,
                "auto-provisioned interactive login surface via `ah desktop login-session`"
            );
        }
        Err(err) => {
            warn!(login_id = %login_id, error = %err, "auto-provision: failed to spawn `ah desktop login-session`");
        }
    }
}

/// Deliver a synthetic "login completed / authenticated" message into the bound
/// session through the unified [`Session::deliver`] entry point, resuming a
/// login-parked session (Interactive-Login-Requests M4, normative decision 6).
///
/// This is the login-completion analog of
/// [`deliver_feedback_response_to_session`](super::feedback) : mirroring
/// `respond_to_feedback`'s completion→resume wiring, a `Pending → Completed`
/// transition delivers a synthetic authenticated message so a task-backed
/// requester parked via `Session::await_login` / `SessionEvent::LoginRequired`
/// resumes and retries the provider call. The deliverer is
/// [`SessionDeliverer::System`] — the completion is auto-detected by the
/// `verifyLogin` detector after the credential carry re-verifies against the
/// automation profile, not entered by a human — so Prevented-Halts accounting
/// reuses the existing `SessionResumed{deliverer}` field.
///
/// Best-effort: a login request with no bound session (a task-less `ah ask`,
/// which instead unblocks by long-polling the record) is a no-op here; a
/// delivery that cannot reach a backend is logged and ignored (the DB row and
/// the long-poll remain authoritative). This never runs for a non-`Completed`
/// terminal transition (`Withdrawn` / `Expired`), which the requester observes
/// as a clean failure.
async fn deliver_login_completion_to_session(state: &AppState, record: &LoginRequestRecord) {
    let Some(session_id) = record.session_id.clone() else {
        return;
    };

    // A synthetic system message telling the resumed process the login it parked
    // on is now complete and the automation profile is authenticated, so it may
    // retry the provider call.
    let message = format!(
        "Login to {} completed; the automation profile is authenticated. Retry the provider call.",
        record.provider
    );

    // Resolve the session's authoritative persisted status to route push-vs-resume.
    let status = match state.session_store.get_session(&session_id).await {
        Ok(Some(internal)) => internal.session.status,
        Ok(None) => {
            warn!(session_id = %session_id, "login-request session not found; skipping delivery");
            return;
        }
        Err(err) => {
            warn!(session_id = %session_id, error = %err, "failed to load login-request session for delivery");
            return;
        }
    };

    if let Err(err) = crate::session_delivery::deliver_to_session(
        state.session_store.clone(),
        state.task_controller.clone(),
        None,
        &session_id,
        status,
        &message,
        ah_running_agent::SessionDeliverer::System,
    )
    .await
    {
        warn!(
            session_id = %session_id,
            login_id = %record.id.0,
            error = %err,
            "failed to deliver login completion through Session::deliver"
        );
    }
}

// =============================================================================
// Login Request Endpoints
// =============================================================================

/// Create a top-level login request (no task or session required).
///
/// POST /api/v1/login-requests
pub async fn create_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateLoginRequest>,
) -> ServerResult<Json<CreateLoginResponse>> {
    Ok(Json(
        create_login_request_inner(&tenant_ctx, &state, request).await?,
    ))
}

/// Create a task-linked login request.
///
/// POST /api/v1/tasks/{id}/login-requests
///
/// Mirrors `create_feedback_for_task`: the path task id is authoritative and
/// overrides any `task_id` in the body.
pub async fn create_login_request_for_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(mut request): Json<CreateLoginRequest>,
) -> ServerResult<Json<CreateLoginResponse>> {
    request.task_id = Some(task_id);
    Ok(Json(
        create_login_request_inner(&tenant_ctx, &state, request).await?,
    ))
}

/// List login requests, with optional filtering.
///
/// GET /api/v1/login-requests
pub async fn list_login_requests(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(filters): Query<LoginRequestFilterQuery>,
) -> ServerResult<Json<LoginRequestListResponse>> {
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    let status_filter = filters.status.as_ref().and_then(|s| s.parse::<DbLoginStatus>().ok());

    let filter = LoginRequestFilter {
        task_id: filters.task_id.clone(),
        session_id: filters.session_id.clone(),
        provider: filters.provider.clone(),
        status: status_filter,
        limit: filters.limit,
        offset: filters.offset,
    };

    let records = store.list(&filter).await?;
    let total = records.len() as i64;
    let items: Vec<LoginRequestResponse> = records.iter().map(record_to_response).collect();

    Ok(Json(LoginRequestListResponse { items, total }))
}

/// Get a specific login request.
///
/// GET /api/v1/login-requests/{id}
pub async fn get_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
) -> ServerResult<Json<LoginRequestResponse>> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    let record = store
        .get(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    Ok(Json(record_to_response(&record)))
}

/// Resolve the login surface a **viewer** should present, decided by the
/// viewer's environment rather than the requester's
/// (Interactive-Login-Requests M5, normative decision 5).
///
/// GET /api/v1/login-requests/{id}/surface
///
/// This is the surface-attach/open seam: when the WebUI opens a "LOGIN REQUIRED"
/// Inbox card it calls this with the viewer's context (`onAhHost` /
/// `hasLocalDisplay`), and is handed the viewer-appropriate surface — a
/// `RemoteView` request-scoped `/novnc/` handle for a remote/browser viewer (the
/// hosted common case, where the requester may be headless), or a `LocalDesktop`
/// window handoff only when the viewer is on the AH host with a usable display.
/// The surface KIND is therefore a function of *where the item is opened*, not
/// where the request was raised.
///
/// Per-request authorization (normative decision 4): the request is fetched
/// through the tenant-scoped store, so a caller in another tenant gets a `404`
/// and can never learn the surface — mirroring the owner check the
/// `/novnc/{id}/…` proxy enforces on the transport itself.
pub async fn get_login_surface(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
    Query(viewer): Query<LoginSurfaceViewerQuery>,
) -> ServerResult<Json<LoginSurfaceResponse>> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    // Tenant-scoped fetch: a request belonging to another tenant is invisible
    // (404), so a surface is never resolvable across tenants.
    let record = store
        .get(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    let viewer_ctx = ViewerContext {
        on_ah_host: viewer.on_ah_host,
        has_local_display: viewer.has_local_display,
    };
    let surface = LoginSurface::for_viewer(&login_id, &record.provider, viewer_ctx);

    let kind = match surface.kind {
        LoginSurfaceKind::LocalDesktop => "local_desktop",
        LoginSurfaceKind::RemoteView => "remote_view",
    };

    Ok(Json(LoginSurfaceResponse {
        request_id: login_id,
        kind: kind.to_string(),
        handle: surface.handle,
    }))
}

/// Transition a login request into a terminal state (complete / withdraw /
/// expire).
///
/// POST /api/v1/login-requests/{id}/transition
///
/// Enforces the status-transition guard in the store: only a `Pending` request
/// may transition, and only into a terminal state; a request already in a
/// terminal state is rejected with a `400 Bad Request`.
pub async fn transition_login_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(login_id): Path<String>,
    Json(request): Json<TransitionLoginRequest>,
) -> ServerResult<Json<TransitionLoginResponse>> {
    let id = parse_login_id(&login_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant_ctx);

    let existing = store
        .get(id)
        .await?
        .ok_or_else(|| ServerError::LoginNotFound(login_id.clone()))?;

    if existing.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot transition login request in '{}' status",
            existing.status
        )));
    }

    let target = contract_to_db_status(&request.status);
    if matches!(target, DbLoginStatus::Pending) {
        return Err(ServerError::BadRequest(
            "Login request transition target must be a terminal state".to_string(),
        ));
    }

    // The store guards the transition again (only Pending → terminal); a
    // rejection surfaces as a 400.
    let record = store
        .transition(id, target)
        .await
        .map_err(|e| ServerError::BadRequest(e.to_string()))?;

    // Interactive-Login-Requests M4 (normative decision 6): a completion fires
    // the resume seam. A `Completed` transition delivers a synthetic
    // authenticated message through `Session::deliver`, resuming a task-backed
    // session parked on `SessionEvent::LoginRequired` so it retries the provider
    // call — mirroring `respond_to_feedback`. A task-less requester instead
    // unblocks by long-polling this record's status (the M1 gateway wait), so it
    // needs no delivery. `Withdrawn` / `Expired` do not resume: the requester
    // observes them as a clean failure.
    if matches!(record.status, DbLoginStatus::Completed) {
        deliver_login_completion_to_session(&state, &record).await;
    }

    Ok(Json(TransitionLoginResponse {
        id: record.id.0.to_string(),
        status: db_to_contract_status(&record.status),
        message: Some(format!("Login request transitioned to {}", record.status)),
    }))
}

#[cfg(test)]
mod auto_provision_tests {
    use super::build_login_session_args;

    /// The raise → provision contract (Credential-Automation M6): a Pending
    /// login request maps to the exact `ah desktop login-session` invocation that
    /// stands up the request-scoped `/novnc/{id}/` RemoteView — keyed by the
    /// request id and scoped to the request's authenticated `--owner` (the tenant
    /// the `/novnc/` proxy later enforces), driving a real Chromium.
    #[test]
    fn login_session_args_are_keyed_by_request_id_owner_and_provider() {
        let args = build_login_session_args("42", "org-abc", "chatgpt", "real-chromium");
        assert_eq!(
            args,
            vec![
                "desktop",
                "login-session",
                "--request-id",
                "42",
                "--owner",
                "org-abc",
                "--service",
                "chatgpt",
                "--browser",
                "real-chromium",
            ]
        );
        // The request id keys the /novnc/{id}/ proxy scope, the owner is the
        // proxy's caller check, and the engine is a real (non-Electron) Chromium.
        let rid = args.iter().position(|a| a == "--request-id").map(|i| &args[i + 1]);
        assert_eq!(rid.map(String::as_str), Some("42"));
        let owner = args.iter().position(|a| a == "--owner").map(|i| &args[i + 1]);
        assert_eq!(owner.map(String::as_str), Some("org-abc"));
        assert!(args.iter().any(|a| a == "real-chromium"));
    }
}
