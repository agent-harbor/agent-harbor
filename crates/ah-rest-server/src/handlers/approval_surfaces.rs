// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prepared surface of an approval request (APR-AREQ3 and APR-AREQ5 of
//! `specs/Interactive-Login-Requests.md`; milestone AQ4 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`).
//!
//! An approval request for a step only a person performs may carry a live
//! browser page prepared up to that step (`ApprovalSurface`). The page is
//! hosted by the login request's surface provider (`ah desktop login-session
//! --approval-surface`: a real Chromium under a nested compositor, reached by
//! the request-scoped `/novnc/{id}/…` proxy), and it is **not recorded**: its
//! window carries an application identity the screen-activity exclusions never
//! capture (`ah_screen_activity::exclusions::approval_surface_app_id`).
//!
//! The server drives the browser over its debugging pipe, whose other end only
//! the server holds (`crate::approval_surface_hosts`); the browser opens no
//! debugging port and writes no `DevToolsActivePort` file (APR-AREQ6). The
//! person's handle, the heartbeat and the `/novnc/` view need the person
//! credential of the request (`crate::person_credential`): the handle asks the
//! operating system to confirm the person, the heartbeat and the view accept
//! only a confirmation already given.
//!
//! Agent Harbor prepares the page; the agent's actions reach it only through
//! [`post_surface_action`], whose guard (`ah_approval_surface::GuardedSurface`)
//! navigates, clicks and fills ordinary fields but **never types into a
//! payment, identity or address field**; every refusal is audited on the
//! request. The agent has no raw keyboard, no script, no DevTools endpoint and
//! no noVNC handle ([`get_approval_surface`] is a person's).
//!
//! Without the payment capability the person pays on the surface. With a
//! payment grant that covered the request (`coveredBy`: within the grant's caps
//! and payees, [`crate::handlers::session_capabilities::reserve_cover`]) the
//! agent asks for [`SurfaceAction::FillPayment`] and Agent Harbor fills the
//! payment fields itself from the vault payment method the request names
//! (`crate::payment_methods`). The details go from the vault into the page's
//! fields and nowhere else: not into a response, a delivered message, an audit
//! entry or a log. A payment over the grant's cap, or to another payee, is not
//! covered, stays a request a person decides, and is never filled by the agent.
//!
//! Completion is the person's confirmation (approving the request) or one Agent
//! Harbor verifies ([`verify_surface_completion`]): the page has reached the
//! confirmation page the request named, which Agent Harbor reads itself.
//!
//! Routes:
//! - GET  /api/v1/approval-requests/{id}/surface          - a person's handle
//! - POST /api/v1/approval-requests/{id}/surface/heartbeat - a viewer's liveness
//! - POST /api/v1/approval-requests/{id}/surface/actions  - the agent's actions
//! - POST /api/v1/approval-requests/{id}/surface/verify   - verify completion

use ah_approval_surface::completion::url_is_under;
use ah_approval_surface::{
    CdpPageDriver, DriverError, FieldClass, GuardedSurface, PaymentAuthority, SurfaceError,
};
use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceKind, ViewerContext};
use ah_local_db::{LoginRequestRecord, LoginRequestStore, LoginStatus as DbStatus, TenantContext};
use ah_rest_api_contract::{
    ApprovalActorKind, ApprovalAuditEvent, ApprovalCompletion, ApprovalDecisionRecord,
    ApprovalDocument, ApprovalOutcome, ApprovalRequest, ApprovalStepKind, ApprovalSurface,
    LoginSurfaceResponse, LoginSurfaceViewerQuery, SurfaceAction, SurfaceActionResult,
    SurfaceField,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method},
};
use tracing::warn;

use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{
    Caller, Confirmation, approval_document, audit_entry, load_request, now_timestamp, push_audit,
    release_session, request_response, require_person, require_person_credential, resolve_caller,
    retire_surface, set_field, store_error,
};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;

/// The document key that records that the vault fill ran for a request (one
/// fill per request, claimed before anything is typed).
const FILL_KEY: &str = "surfaceFill";

/// The longest selector echoed into an audit entry or a log.
const MAX_LOGGED_SELECTOR_CHARS: usize = 120;

fn clipped(selector: &str) -> String {
    selector.chars().take(MAX_LOGGED_SELECTOR_CHARS).collect()
}

/// What the surface of a request may be used for now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    /// The request waits for a person: the agent prepares the page.
    Preparing,
    /// A payment grant covered the request: the vault fill is allowed.
    Covered,
}

/// The surface of `record`, and what it may be used for, or why it may not be.
fn open_surface(
    record: &LoginRequestRecord,
    document: &ApprovalDocument,
) -> ServerResult<(ApprovalSurface, Access)> {
    let surface = document.surface.clone().ok_or_else(|| {
        ServerError::NotFound(format!("Approval request {} carries no surface", record.id))
    })?;
    if record.is_pending() {
        return Ok((surface, Access::Preparing));
    }
    let covered_payment = record.status == DbStatus::Completed
        && crate::handlers::approvals::settled_without_person(document)
        && document.step.kind == ApprovalStepKind::Payment
        && surface.payment_method.is_some();
    if covered_payment {
        return Ok((surface, Access::Covered));
    }
    Err(ServerError::Conflict(format!(
        "the surface of approval request {} is closed ('{}')",
        record.id, record.status
    )))
}

/// The driver of the browser that hosts request `id`'s surface, over the
/// debugging pipe the server holds.
async fn connect_surface(state: &AppState, id: &str) -> ServerResult<CdpPageDriver> {
    state.approval_surface_hosts.driver(id).await
}

/// Record a refusal on the request (which stays as it was) and answer `403`.
async fn refuse_action(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    caller: &Caller,
    what: &str,
    error: &SurfaceError,
) -> ServerError {
    let detail = format!("surface {what}: {error}");
    let entry = audit_entry(
        ApprovalAuditEvent::Refused,
        Some(caller),
        None,
        Some(detail.clone()),
    );
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    if let Err(failure) = store
        .update_approval(record.id, |_current, document| {
            push_audit(document, &entry)?;
            Ok(None)
        })
        .await
    {
        warn!(request_id = %record.id, error = %failure, "a surface refusal could not be audited");
    }
    tracing::warn!(
        target: "ah_audit",
        event = "surface_refused",
        request_id = %record.id,
        actor = %caller.id,
        reason = %error,
        "an approval surface action was refused"
    );
    ServerError::Forbidden(error.to_string())
}

/// The REST error for a surface error that is not a refusal.
fn action_error(error: SurfaceError) -> ServerError {
    match error {
        SurfaceError::Driver(
            DriverError::Connect(_)
            | DriverError::Exposed(_)
            | DriverError::Protocol(_)
            | DriverError::Timeout,
        ) => ServerError::ServiceUnavailable(error.to_string()),
        other => ServerError::BadRequest(other.to_string()),
    }
}

fn class_name(class: FieldClass) -> &'static str {
    match class {
        FieldClass::Payment(_) => "payment",
        FieldClass::Identity => "identity",
        FieldClass::Address => "address",
        FieldClass::Other => "other",
    }
}

// =============================================================================
// The viewer's handle
// =============================================================================

/// GET /api/v1/approval-requests/{id}/surface
///
/// The handle a **person** opens to complete the step on the prepared page,
/// chosen by the viewer's environment as a login surface's is
/// ([`LoginSurface::for_viewer`]): the request-scoped, owner-checked `/novnc/`
/// path, or a local window. An agent's credential is refused: the handle is
/// full control of the page, payment fields included. On a single-user daemon
/// it also needs the person credential (APR-AREQ6): the person's UI credential,
/// confirmed by the operating system for this request, asked for here.
#[utoipa::path(
    get,
    path = "/api/v1/approval-requests/{id}/surface",
    params(("id" = String, Path, description = "The approval request id"),
        ("onAhHost" = Option<bool>, Query, description = "The viewer opens the request on the Agent Harbor host itself"),
        ("hasLocalDisplay" = Option<bool>, Query, description = "The viewer's environment has a usable interactive display")),
    responses(
        (status = 200, description = "The handle a person opens to complete the step on the prepared page: a local window or the request-scoped remote view", body = ah_rest_api_contract::LoginSurfaceResponse),
        (status = 400, description = "Malformed id", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential, or no person credential (APR-AREQ6)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, or one that carries no surface", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The request is no longer pending, so its surface is closed", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn get_approval_surface(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(viewer): Query<LoginSurfaceViewerQuery>,
    headers: HeaderMap,
) -> ServerResult<Json<LoginSurfaceResponse>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "the handle of an approval surface is a person's: an agent's credential cannot open it",
    )?;
    let record = load_request(&state, &tenant, &caller, &id).await?;
    let document = approval_document(&record)?;
    if document.surface.is_none() {
        return Err(ServerError::NotFound(format!(
            "Approval request {id} carries no surface"
        )));
    }
    if !record.is_pending() {
        return Err(ServerError::Conflict(format!(
            "the surface of approval request {id} is closed ('{}')",
            record.status
        )));
    }
    require_person_credential(
        &state,
        &tenant,
        &record,
        &caller,
        &document.category,
        &headers,
        &Method::GET,
        Confirmation::Ask {
            purpose: "opening the page of",
        },
    )
    .await?;
    let request_id = record.id.0.to_string();
    let surface = LoginSurface::for_viewer(
        &request_id,
        "approval",
        ViewerContext {
            on_ah_host: viewer.on_ah_host,
            has_local_display: viewer.has_local_display,
        },
    );
    Ok(Json(LoginSurfaceResponse {
        request_id,
        kind: match surface.kind {
            LoginSurfaceKind::LocalDesktop => "local_desktop",
            LoginSurfaceKind::RemoteView => "remote_view",
        }
        .to_string(),
        handle: surface.handle,
    }))
}

/// POST /api/v1/approval-requests/{id}/surface/heartbeat
///
/// A viewer's liveness ping while the surface is open, as a login surface has
/// (`specs/Login-Surface-Lifecycle.md`): the idle reaper keeps the surface
/// while pings arrive, and a surface that was reaped or died while the request
/// is still pending is provisioned again. A person's, like the handle: it
/// needs the person credential the handle earned (APR-AREQ6), and never asks
/// for one.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests/{id}/surface/heartbeat",
    params(("id" = String, Path, description = "The approval request id")),
    responses(
        (status = 204, description = "Noted; a surface reaped or dead while the request is pending is provisioned again"),
        (status = 400, description = "Malformed id", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential, or no person credential (APR-AREQ6)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, or one that carries no surface", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn post_approval_surface_heartbeat(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ServerResult<axum::http::StatusCode> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "the heartbeat of an approval surface is a viewer's: an agent's credential cannot send it",
    )?;
    let record = load_request(&state, &tenant, &caller, &id).await?;
    let document = approval_document(&record)?;
    let Some(surface) = document.surface else {
        return Err(ServerError::NotFound(format!(
            "Approval request {id} carries no surface"
        )));
    };
    if !record.is_pending() {
        return Ok(axum::http::StatusCode::NO_CONTENT);
    }
    require_person_credential(
        &state,
        &tenant,
        &record,
        &caller,
        &document.category,
        &headers,
        &Method::POST,
        Confirmation::Existing,
    )
    .await?;
    let request_id = record.id.0.to_string();
    crate::handlers::login::touch_surface_heartbeat(&request_id);
    let session_alive = crate::handlers::login::login_session_alive(&request_id);
    if session_alive && !state.approval_surface_hosts.is_live(&request_id) {
        // A display host whose browser the server no longer holds the pipe of
        // (the browser was closed, or the daemon restarted) cannot be driven:
        // replace it.
        crate::handlers::login::reap_login_surface(&request_id).await;
    }
    if !session_alive || !state.approval_surface_hosts.is_live(&request_id) {
        crate::handlers::login::maybe_auto_provision_approval_surface(
            &state,
            &request_id,
            tenant.org_id().as_str(),
            &surface.url,
        );
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

// =============================================================================
// The agent's actions
// =============================================================================

/// POST /api/v1/approval-requests/{id}/surface/actions
///
/// One action on the request's surface through the guard. `navigate`, `click`,
/// `fields` and `type` into an ordinary field work; `type` into a payment,
/// identity or address field is refused and audited, and so is text that looks
/// like a card number or an IBAN, and a click that would submit a form holding
/// such fields (unless the vault fill ran). `fill_payment` fills the payment
/// fields from the request's vault payment method when a payment grant covered
/// the request, and returns which roles it filled, never a value.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests/{id}/surface/actions",
    params(("id" = String, Path, description = "The approval request id")),
    request_body = ah_rest_api_contract::SurfaceAction,
    responses(
        (status = 200, description = "The action ran; `fields` lists the page's fields, `fill_payment` the roles it filled (never a value)", body = ah_rest_api_contract::SurfaceActionResult),
        (status = 400, description = "Malformed id or action, a page the action cannot run on, or a payment request without a payment method or site", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "Refused by the guard and audited: typing into a payment, identity or address field, a submit of such fields, the confirmation page, or a payment fill no grant covered", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, one of another agent's task, or one that carries no surface", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The surface is closed, or a payment fill is already claimed", body = ah_rest_api_contract::ProblemDetails),
        (status = 503, description = "The surface's browser or the vault cannot be reached", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn post_surface_action(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(action): Json<SurfaceAction>,
) -> ServerResult<Json<SurfaceActionResult>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    let document = approval_document(&record)?;
    let (surface, access) = open_surface(&record, &document)?;
    let request_id = record.id.0.to_string();
    // An agent at work keeps the surface warm, as a viewer's heartbeat does.
    crate::handlers::login::touch_surface_heartbeat(&request_id);
    let mut guard = GuardedSurface::new(connect_surface(&state, &request_id).await?);

    let mut result = SurfaceActionResult::default();
    match action {
        SurfaceAction::Navigate { url } => {
            // The confirmation page is where the completed step leads; an agent
            // that could open it would complete the request by itself.
            if let ApprovalCompletion::PageUrlStartsWith { url: confirmation } = &surface.completion
            {
                if url_is_under(&url, confirmation) {
                    let error = SurfaceError::UnsupportedUrl(
                        "the confirmation page of this request is reached by the person completing the step"
                            .to_string(),
                    );
                    return Err(refuse_action(
                        &state, &tenant, &record, &caller, "navigate", &error,
                    )
                    .await);
                }
            }
            guard.navigate(&url).await.map_err(action_error)?;
        }
        SurfaceAction::Click { selector } => {
            let submit_allowed = access == Access::Covered && load_fill_claim(&record).is_some();
            if let Err(error) = guard.click(&selector, submit_allowed).await {
                return Err(surface_failure(
                    &state,
                    &tenant,
                    &record,
                    &caller,
                    &format!("click on '{}'", clipped(&selector)),
                    error,
                )
                .await);
            }
        }
        SurfaceAction::Type { selector, text } => {
            if let Err(error) = guard.type_text(&selector, &text).await {
                return Err(surface_failure(
                    &state,
                    &tenant,
                    &record,
                    &caller,
                    &format!("type into '{}'", clipped(&selector)),
                    error,
                )
                .await);
            }
        }
        SurfaceAction::Fields => {
            result.fields = guard
                .list_fields()
                .await
                .map_err(action_error)?
                .into_iter()
                .map(|field| SurfaceField {
                    selector: field.selector,
                    tag: field.tag,
                    input_type: field.input_type,
                    name: field.name,
                    label: field.label,
                    class: class_name(field.class).to_string(),
                    agent_may_type: field.agent_may_type,
                })
                .collect();
        }
        SurfaceAction::FillPayment => {
            let report = fill_payment(
                &state, &tenant, &record, &document, &surface, access, &caller, &mut guard,
            )
            .await?;
            result.filled = report.filled;
            result.left_for_person = report.left_for_person;
        }
    }
    result.url = guard.url().await.map_err(action_error)?;
    Ok(Json(result))
}

/// A refusal is audited and answered `403`; any other failure is a client or
/// availability error.
async fn surface_failure(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    caller: &Caller,
    what: &str,
    error: SurfaceError,
) -> ServerError {
    match error {
        SurfaceError::SensitiveField { .. }
        | SurfaceError::SensitiveValue { .. }
        | SurfaceError::SubmitRefused { .. }
        | SurfaceError::PaymentRefused(_) => {
            refuse_action(state, tenant, record, caller, what, &error).await
        }
        other => action_error(other),
    }
}

/// When the vault fill of the request was claimed, if it was.
fn load_fill_claim(record: &LoginRequestRecord) -> Option<String> {
    record.approval.as_ref()?.get(FILL_KEY)?.get("at")?.as_str().map(str::to_string)
}

/// Fill the payment fields of the page from the request's vault payment method.
#[allow(clippy::too_many_arguments)]
async fn fill_payment(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    document: &ApprovalDocument,
    surface: &ApprovalSurface,
    access: Access,
    caller: &Caller,
    guard: &mut GuardedSurface<CdpPageDriver>,
) -> ServerResult<ah_approval_surface::FillReport> {
    let denied = |why: &str| {
        SurfaceError::PaymentRefused(ah_approval_surface::PaymentRefusal::NotCovered(
            why.to_string(),
        ))
    };
    // Only a payment a grant covered is filled by Agent Harbor: within the
    // grant's caps and payees, by a capability the session holds. Any other
    // payment, an over-cap one or one to another payee included, is a request a
    // person decides, and the person pays on the surface.
    let Some(method_id) = surface.payment_method.as_deref() else {
        return Err(ServerError::BadRequest(
            "this request names no payment method to fill from".to_string(),
        ));
    };
    // The record whose authority the fill runs under: the covering grant, or
    // the policy record whose entry settled the payment (APR-AREQ9: an
    // unattended payment still pays only from the vault).
    let policy_record = document
        .decision
        .as_ref()
        .and_then(|decision| decision.subject.as_deref())
        .and_then(|subject| subject.strip_prefix("policy:"))
        .and_then(|rest| rest.split('@').next())
        .map(str::to_string);
    let (authority_label, grant_id) = match (document.covered_by.as_deref(), &policy_record) {
        (Some(grant), _) => (format!("grant {grant}"), Some(grant.to_string())),
        (None, Some(policy)) => (
            format!("workspace policy record {policy}"),
            Some(policy.clone()),
        ),
        (None, None) => (String::new(), None),
    };
    let Some(grant_id) = grant_id.as_deref().filter(|_| access == Access::Covered) else {
        let error =
            denied("no payment grant covered this request, so a person pays on the surface");
        return Err(refuse_action(state, tenant, record, caller, "fill payment", &error).await);
    };
    // A request covered before this deployment stopped meeting APR-AREQ6 is
    // paid by the person, like any other.
    if let Err(why) = crate::person_credential::apr_areq6_status(state) {
        let error = denied(&crate::person_credential::payment_refusal(&why));
        return Err(refuse_action(state, tenant, record, caller, "fill payment", &error).await);
    }
    let Some(site) = document.step.site.as_deref() else {
        return Err(ServerError::BadRequest(
            "a payment request must name its site (step.site)".to_string(),
        ));
    };
    let authority = PaymentAuthority::for_site(site).map_err(ServerError::BadRequest)?;
    let methods = state.config.payment_methods.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "no payment method store is configured on this server".to_string(),
        )
    })?;

    // The vault is unlocked and read off the async threads (key derivation is
    // slow); the method is zeroized when it is dropped at the end of the fill.
    let wanted = method_id.to_string();
    let method = tokio::task::spawn_blocking(move || methods.load(&wanted))
        .await
        .map_err(|_| ServerError::ServiceUnavailable("the vault read did not finish".to_string()))?
        .map_err(ServerError::ServiceUnavailable)?;
    if let (Some(wanted), Some(held)) = (&document.step.currency, &method.currency) {
        if !wanted.eq_ignore_ascii_case(held) {
            let error = denied("the payment method pays in another currency than the request");
            return Err(refuse_action(state, tenant, record, caller, "fill payment", &error).await);
        }
    }

    // One fill per request, claimed before anything is typed (inside the
    // store's transaction), so two racing calls cannot both fill.
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let claim = serde_json::json!({ "at": now_timestamp(), "by": caller.id });
    store
        .update_approval(record.id, |_current, stored| {
            if stored.get(FILL_KEY).is_some_and(|v| !v.is_null()) {
                return Err(ah_local_db::Error::generic(
                    "Cannot transition: already filled",
                ));
            }
            set_field(stored, FILL_KEY, &claim)?;
            Ok(None)
        })
        .await
        .map_err(|error| {
            if error.to_string().contains("already filled") {
                ServerError::Conflict(
                    "the payment of this request was already filled from the vault".to_string(),
                )
            } else {
                store_error(error)
            }
        })?;

    match guard.fill_payment(&authority, &method).await {
        Ok(report) => {
            // Each payment is audited, on the request and on the grant that
            // covered it: the method's id and the roles filled, never a value.
            let detail = format!(
                "payment fields filled from vault payment method '{method_id}' under {authority_label}: {}",
                report.filled.join(", ")
            );
            let entry = audit_entry(
                ApprovalAuditEvent::Used,
                Some(caller),
                Some(grant_id),
                Some(detail.clone()),
            );
            if let Err(error) = store
                .update_approval(record.id, |_current, stored| {
                    push_audit(stored, &entry)?;
                    Ok(None)
                })
                .await
            {
                warn!(request_id = %record.id, error = %error, "a payment fill could not be audited on the request");
            }
            if let Ok(grant) = crate::handlers::approvals::parse_id(grant_id) {
                let grant_entry = audit_entry(
                    ApprovalAuditEvent::Used,
                    Some(caller),
                    None,
                    Some(format!("approval request {}: {detail}", record.id)),
                );
                if let Err(error) = store
                    .update_approval(grant, |_current, stored| {
                        push_audit(stored, &grant_entry)?;
                        Ok(None)
                    })
                    .await
                {
                    warn!(grant_id, error = %error, "a payment fill could not be audited on its grant");
                }
            }
            Ok(report)
        }
        Err(error) => {
            // Nothing (or only part) was entered and the fill did not complete:
            // release the claim so it can be tried again.
            if let Err(failure) = store
                .update_approval(record.id, |_current, stored| {
                    set_field(stored, FILL_KEY, &serde_json::Value::Null)?;
                    Ok(None)
                })
                .await
            {
                warn!(request_id = %record.id, error = %failure, "a failed payment fill's claim could not be released");
            }
            Err(surface_failure(state, tenant, record, caller, "fill payment", error).await)
        }
    }
}

// =============================================================================
// Verified completion
// =============================================================================

/// POST /api/v1/approval-requests/{id}/surface/verify
///
/// Complete a request whose completion is `page_url_starts_with` once the
/// surface's page is at that confirmation page: Agent Harbor reads the page's
/// address itself (the caller's claim is not asked), approves the request as
/// the verification and resumes the parked session. A page that is not there
/// yet is a `409` and the request stays pending.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests/{id}/surface/verify",
    params(("id" = String, Path, description = "The approval request id")),
    responses(
        (status = 200, description = "The surface reached the confirmation page: the request is approved as the verification and the parked session resumes", body = ApprovalRequest),
        (status = 400, description = "Malformed id, or a request a person's confirmation completes", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, one of another agent's task, or one that carries no surface", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The request is no longer pending, or the page is not at the confirmation page yet", body = ah_rest_api_contract::ProblemDetails),
        (status = 503, description = "The surface's browser cannot be reached", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn verify_surface_completion(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ApprovalRequest>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    let document = approval_document(&record)?;
    let surface = document.surface.clone().ok_or_else(|| {
        ServerError::NotFound(format!("Approval request {id} carries no surface"))
    })?;
    let ApprovalCompletion::PageUrlStartsWith { url: confirmation } = &surface.completion else {
        return Err(ServerError::BadRequest(
            "this request is completed by a person's confirmation, not by a page Agent Harbor can verify"
                .to_string(),
        ));
    };
    if !record.is_pending() {
        return Err(ServerError::Conflict(format!(
            "Cannot verify approval request in '{}' status",
            record.status
        )));
    }
    let request_id = record.id.0.to_string();
    let mut guard = GuardedSurface::new(connect_surface(&state, &request_id).await?);
    let page = guard.url().await.map_err(action_error)?;
    if !url_is_under(&page, confirmation) {
        return Err(ServerError::Conflict(
            "the surface's page is not at the confirmation page yet".to_string(),
        ));
    }

    let decision = ApprovalDecisionRecord {
        outcome: ApprovalOutcome::Approved,
        decided_by: "surface-verification".to_string(),
        decided_at: now_timestamp(),
        approved_text: None,
        edited: false,
        reason: Some("the surface reached the confirmation page".to_string()),
        // The person completed the step on the surface.
        kind: Some(ah_rest_api_contract::DecisionKind::Person),
        subject: None,
        policy: None,
    };
    let mut entry = audit_entry(
        ApprovalAuditEvent::Approved,
        None,
        None,
        Some(format!(
            "verified: the surface reached the confirmation page {confirmation}"
        )),
    );
    entry.actor_kind = ApprovalActorKind::System;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let updated = store
        .update_approval(record.id, |current, stored| {
            if !current.is_pending() {
                return Err(ah_local_db::Error::generic(format!(
                    "Cannot transition login request in '{}' status",
                    current.status
                )));
            }
            set_field(stored, "decision", &decision)?;
            set_field(stored, "pendingGrant", &serde_json::Value::Null)?;
            push_audit(stored, &entry)?;
            Ok(Some(DbStatus::Completed))
        })
        .await
        .map_err(store_error)?;
    retire_surface(&state, &tenant, &updated.id.0.to_string());
    if let Some(session_id) = updated.session_id.as_deref() {
        let message = format!(
            "Approval request {} is complete: the person completed this step on the prepared page and Agent Harbor verified the confirmation page. Do not repeat it: {}",
            updated.id, document.step.summary
        );
        release_session(
            &state,
            session_id,
            document.pending_grant.is_some(),
            Some(&message),
            &updated.id.0.to_string(),
        )
        .await;
    }
    Ok(Json(request_response(&updated)?))
}
