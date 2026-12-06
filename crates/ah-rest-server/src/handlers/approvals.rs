// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Approval requests (`specs/Interactive-Login-Requests.md` § Approval requests
//! and session capabilities, APR-AREQ1, APR-AREQ2 and APR-AREQ4).
//!
//! An approval request is a kind of the durable request the login handlers
//! (`handlers/login.rs`) serve: the same store (`login_requests`, row kind
//! `approval`), the same lifecycle (`Pending → Completed | Expired |
//! Withdrawn`), the same resume through `Session::deliver`, and a REST
//! resource that a requester without a session long-polls.
//!
//! A step the session holds a capability for (`handlers/capabilities.rs`) needs
//! no person: the request is announced in the inbox and waits the grant's
//! cancel window, then completes on the grant's authority; a person cancels it
//! (`withdraw`) until then. A window of `0` completes the request at once
//! without an inbox notice. Either way the use is audited on the grant and on
//! the request.
//!
//! Who may decide. The decision is a person's, and a person holding the
//! request's Organizational-Context category: [`resolve_caller`] tells a
//! person from an agent by the credential (an SDK token or a JWT with the
//! `agent` role is an agent's), and the category is checked against the
//! caller's grants resolved by [`crate::grantee_resolver::GranteeResolver`]
//! from the authenticated principal and the merged org configuration, never
//! from a header. An attempt that fails either check is refused with `403`
//! and audited on the request, which stays as it was.
//!
//! The person credential (APR-AREQ6, [`require_person_credential`]). On a
//! single-user daemon, with or without REST authentication, a decision also
//! needs the person's UI credential and an operating-system confirmation of
//! the person bound to the request (`crate::person_credential`): a process of
//! the same user that reaches the loopback port with no credential, or with
//! one but without the person's confirmation, is refused and audited like an
//! agent.
//!
//! Routes:
//! - POST /api/v1/approval-requests                    - raise a request
//! - GET  /api/v1/approval-requests                    - list requests
//! - GET  /api/v1/approval-requests/{id}               - get one (long-poll target)
//! - POST /api/v1/approval-requests/{id}/decision      - approve, edit-and-approve or reject
//! - POST /api/v1/approval-requests/{id}/withdraw      - withdraw (cancel a granted step)

use crate::error::{ServerError, ServerResult};
use crate::handlers::login::deliver_system_message_to_session;
use crate::handlers::session_capabilities::{CoverSet, cancel_use, reserve_covers};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::{
    CreateApprovalRequestParams, LoginRequestFilter, LoginRequestId, LoginRequestRecord,
    LoginRequestStore, LoginStatus as DbStatus, RequestKind, TenantContext,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    APPROVAL_CATEGORIES, ApprovalActorKind, ApprovalAuditEntry, ApprovalAuditEvent,
    ApprovalDecisionRecord, ApprovalDecisionRequest, ApprovalDocument, ApprovalListQuery,
    ApprovalOutcome, ApprovalRequest, ApprovalRequestLinks, ApprovalRequestList, ApprovalStep,
    ApprovalStepKind, ApprovalSurface, ApprovalVerdict, CreateApprovalRequest, LoginStatus,
    PendingGrant, PreparedOrder, SessionEvent, WithdrawApprovalRequest,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method},
};
use chrono::{DateTime, SecondsFormat, Utc};
use tracing::warn;

/// The timestamp format the store compares lexicographically
/// (ISO 8601, UTC, milliseconds).
pub(crate) fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn now_timestamp() -> String {
    timestamp(Utc::now())
}

// =============================================================================
// Who is calling
// =============================================================================

/// The caller of an approval route: who, and whether a person or an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// A stable identity for the audit trail.
    pub id: String,
    /// Person or agent.
    pub kind: ApprovalActorKind,
    /// For an SDK-token caller, the task the token is scoped to: an agent sees
    /// and withdraws only its own task's requests.
    pub task_scope: Option<String>,
}

/// Tell a person from an agent by the credential the request carried.
///
/// An SDK token (`Authorization: AhSdkToken …`, the credential a session's
/// agent holds) is an agent's, as is a JWT carrying the `agent` role. Anything
/// else is a person: the authenticated user of the request, or, in a local
/// single-user server with no authentication, the developer at the keyboard.
/// The distinction comes from the credential the server validated, never from
/// a header the caller sets.
pub fn resolve_caller(
    principal: &RequestPrincipal,
    tenant_principal: &AuthenticatedTenantPrincipal,
    sdk: Option<&SdkAuthContext>,
) -> Caller {
    if let Some(sdk) = sdk {
        return Caller {
            id: format!("agent:{}", sdk.subject),
            kind: ApprovalActorKind::Agent,
            task_scope: Some(sdk.task_id.clone()),
        };
    }
    if let Some(claims) = principal.0.as_ref() {
        let is_agent = claims.roles.iter().any(|role| role == "agent");
        return Caller {
            id: if is_agent {
                format!("agent:{}", claims.sub)
            } else {
                claims.sub.clone()
            },
            kind: if is_agent {
                ApprovalActorKind::Agent
            } else {
                ApprovalActorKind::Person
            },
            task_scope: None,
        };
    }
    Caller {
        id: tenant_principal.user_id.clone().unwrap_or_else(|| "local-user".to_string()),
        kind: ApprovalActorKind::Person,
        task_scope: None,
    }
}

/// Refuse a caller that is not a person.
pub(crate) fn require_person(caller: &Caller, message: &str) -> ServerResult<()> {
    if caller.kind == ApprovalActorKind::Person {
        Ok(())
    } else {
        tracing::warn!(
            target: "ah_audit",
            event = "agent_refused",
            actor = %caller.id,
            reason = message,
            "an agent's credential was refused"
        );
        Err(ServerError::Forbidden(message.to_string()))
    }
}

/// Whether the caller holds `category`, resolved from the authenticated
/// principal and the merged org configuration (a solo single-user developer
/// holds every category; an authenticated principal holds what its roles
/// grant; anything unbound holds nothing).
pub(crate) async fn caller_holds(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    category: RequestCategory,
) -> bool {
    let (_role, authority) =
        state.grantee_resolver.resolve(principal.0.as_ref(), tenant, None, None).await;
    authority.authenticated && authority.bound_identity && authority.holds(category)
}

/// Whether the caller holds `category` in catalog workspace `workspace_uid`'s
/// org configuration (APR-AREQ11): a workspace's capability policy is changed
/// under `org.change` there, not under the tenant's alone. `None` is the
/// tenant's configuration ([`caller_holds`]).
pub(crate) async fn caller_holds_in_workspace(
    state: &AppState,
    tenant: &TenantContext,
    principal: &RequestPrincipal,
    category: RequestCategory,
    workspace_uid: Option<&str>,
) -> bool {
    let (_role, authority) = state
        .grantee_resolver
        .resolve_in_workspace(principal.0.as_ref(), tenant, workspace_uid)
        .await;
    authority.authenticated && authority.bound_identity && authority.holds(category)
}

// =============================================================================
// Documents and conversions
// =============================================================================

fn parse_category(raw: &str) -> ServerResult<RequestCategory> {
    RequestCategory::parse(raw)
        .filter(|category| APPROVAL_CATEGORIES.contains(category))
        .ok_or_else(|| {
            ServerError::BadRequest(format!(
                "category must be one of publication.approve, spend.approve, legal.approve; got '{raw}'"
            ))
        })
}

/// The category a stored request's decider must hold: one of
/// [`APPROVAL_CATEGORIES`], or, for a step only Agent Harbor's site-pack gates
/// raise ([`ApprovalStepKind::gate_raised_category`]: a pack version's run,
/// `handlers/site_pack_approvals.rs`, under `org.change`;
/// its promotion to the organization's set, under `org.change`; its
/// publication outward, under `publication.approve`), exactly that kind's
/// category.
fn decision_category(document: &ApprovalDocument) -> ServerResult<RequestCategory> {
    if let Some(required) = document.step.kind.gate_raised_category() {
        return RequestCategory::parse(&document.category)
            .filter(|category| *category == required)
            .ok_or_else(|| {
                ServerError::BadRequest(format!(
                    "a site pack's approval request of this kind needs category {}; got '{}'",
                    required.as_str(),
                    document.category
                ))
            });
    }
    parse_category(&document.category)
}

pub(crate) fn parse_expiry(raw: &str) -> ServerResult<String> {
    let at = DateTime::parse_from_rfc3339(raw.trim())
        .map_err(|error| ServerError::BadRequest(format!("expiresAt is not ISO 8601: {error}")))?
        .with_timezone(&Utc);
    if at <= Utc::now() {
        return Err(ServerError::BadRequest(
            "expiresAt is already past".to_string(),
        ));
    }
    Ok(timestamp(at))
}

pub(crate) fn parse_id(raw: &str) -> ServerResult<LoginRequestId> {
    raw.parse::<i64>()
        .map(LoginRequestId)
        .map_err(|_| ServerError::BadRequest(format!("Invalid request ID: '{raw}'")))
}

pub(crate) fn approval_document(record: &LoginRequestRecord) -> ServerResult<ApprovalDocument> {
    let value = record.approval.clone().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "request {} carries no approval document",
            record.id
        ))
    })?;
    serde_json::from_value(value)
        .map_err(|error| ServerError::BadRequest(format!("malformed approval document: {error}")))
}

pub(crate) fn contract_status(status: DbStatus) -> LoginStatus {
    match status {
        DbStatus::Pending => LoginStatus::Pending,
        DbStatus::Completed => LoginStatus::Completed,
        DbStatus::Expired => LoginStatus::Expired,
        DbStatus::Withdrawn => LoginStatus::Withdrawn,
    }
}

pub(crate) fn parse_status_filter(raw: Option<&String>) -> ServerResult<Option<DbStatus>> {
    raw.map(|status| {
        status
            .parse::<DbStatus>()
            .map_err(|_| ServerError::BadRequest(format!("unknown status '{status}'")))
    })
    .transpose()
}

fn request_links(id: &str) -> ApprovalRequestLinks {
    let base = format!("/api/v1/approval-requests/{id}");
    ApprovalRequestLinks {
        self_link: base.clone(),
        decision: format!("{base}/decision"),
        withdraw: format!("{base}/withdraw"),
    }
}

pub(crate) fn request_response(record: &LoginRequestRecord) -> ServerResult<ApprovalRequest> {
    let document = approval_document(record)?;
    let id = record.id.0.to_string();
    let settled_by = document.decision.as_ref().map(ApprovalDecisionRecord::settled_by_label);
    Ok(ApprovalRequest {
        links: request_links(&id),
        id,
        status: contract_status(record.status),
        category: document.category,
        step: document.step,
        evidence: document.evidence,
        task_id: record.task_id.clone(),
        session_id: record.session_id.clone(),
        requested_by: document.requested_by,
        surface: document.surface,
        created_at: record.created_at.clone(),
        completed_at: record.completed_at.clone(),
        expires_at: record.expires_at.clone(),
        decision: document.decision,
        covered_by: document.covered_by,
        also_covered_by: document.also_covered_by,
        pending_grant: document.pending_grant,
        pending_policy: document.pending_policy,
        settled_by,
        policy_revision: None,
        audit: document.audit,
    })
}

/// `response` with the current revision of the capability policy its step's
/// workspace reads, when it answers an agent (APR-AREQ11): every answer to an
/// agent or the gateway acting for it about a held step carries it, so the
/// gateway notices a change at its next exchange with the server. A person's
/// answer carries none: the person reads the policy itself, and the lookup
/// would only add transactions to the person's decision path.
pub(crate) async fn with_policy_revision(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    mut response: ApprovalRequest,
) -> ApprovalRequest {
    if caller.kind == ApprovalActorKind::Person {
        return response;
    }
    let workspace = match response.session_id.as_deref() {
        Some(session) => crate::handlers::capability_policy::session_workspace(
            state.db.as_ref(),
            tenant,
            session,
        )
        .await
        .ok()
        .flatten(),
        None => None,
    };
    response.policy_revision = crate::handlers::capability_policy::policy_revision(
        state.db.as_ref(),
        tenant,
        workspace.as_deref(),
    )
    .await
    .ok();
    response
}

/// Whether `expires_at` (a store timestamp) is before now. A missing expiry
/// never lapses.
pub(crate) fn is_past(expires_at: Option<&str>) -> bool {
    expires_at.is_some_and(|expiry| expiry < now_timestamp().as_str())
}

pub(crate) fn audit_entry(
    event: ApprovalAuditEvent,
    caller: Option<&Caller>,
    grant: Option<&str>,
    detail: Option<String>,
) -> ApprovalAuditEntry {
    ApprovalAuditEntry {
        at: now_timestamp(),
        event,
        actor: caller.map(|caller| caller.id.clone()),
        actor_kind: caller.map(|caller| caller.kind).unwrap_or(ApprovalActorKind::System),
        grant: grant.map(str::to_string),
        detail,
        policy_change: None,
    }
}

/// Append `entry` to the `audit` array of a stored document.
pub(crate) fn push_audit(
    document: &mut serde_json::Value,
    entry: &ApprovalAuditEntry,
) -> ah_local_db::Result<()> {
    let entry = serde_json::to_value(entry).map_err(|error| {
        ah_local_db::Error::generic(format!("unserializable audit entry: {error}"))
    })?;
    let object = document
        .as_object_mut()
        .ok_or_else(|| ah_local_db::Error::generic("approval document is not an object"))?;
    object
        .entry("audit")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| ah_local_db::Error::generic("approval audit is not an array"))?
        .push(entry);
    Ok(())
}

pub(crate) fn set_field<T: serde::Serialize>(
    document: &mut serde_json::Value,
    key: &str,
    value: &T,
) -> ah_local_db::Result<()> {
    let value = serde_json::to_value(value)
        .map_err(|error| ah_local_db::Error::generic(format!("unserializable {key}: {error}")))?;
    document
        .as_object_mut()
        .ok_or_else(|| ah_local_db::Error::generic("approval document is not an object"))?
        .insert(key.to_string(), value);
    Ok(())
}

/// A store error from a guarded step that found the request not pending, as the
/// `400` the login transitions answer with.
pub(crate) fn store_error(error: ah_local_db::Error) -> ServerError {
    let message = error.to_string();
    if message.contains("Cannot transition") {
        ServerError::Conflict(message)
    } else {
        ServerError::Database(error)
    }
}

// =============================================================================
// Loading with scope
// =============================================================================

/// Whether `caller` may read or act on `record`. A person may (the tenant scope
/// of every query keeps it to their organization). An agent sees only its own:
/// the requests of the task its token is scoped to, or, for an agent
/// credential with no task scope (a JWT with the `agent` role), those it raised
/// itself. A request carries the exact message, the evidence and the
/// counterparties, so another session's must not leak to an agent, and an agent
/// that cannot load a request cannot withdraw it or drive its surface either.
pub(crate) fn caller_may_see(caller: &Caller, record: &LoginRequestRecord) -> bool {
    match &caller.task_scope {
        Some(task) => record.task_id.as_deref() == Some(task.as_str()),
        None if caller.kind == ApprovalActorKind::Agent => {
            record.owner.as_deref() == Some(caller.id.as_str())
        }
        None => true,
    }
}

/// The approval request `raw_id`, expired on the spot if its expiry has
/// passed (so a requester long-polling the resource sees `Expired` without
/// waiting for the sweep). `NotFound` for another kind, another tenant, or a
/// request the agent caller may not see ([`caller_may_see`]).
pub(crate) async fn load_request(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    raw_id: &str,
) -> ServerResult<LoginRequestRecord> {
    let id = parse_id(raw_id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let record = store
        .get(id)
        .await?
        .filter(|record| record.kind == RequestKind::Approval)
        .filter(|record| caller_may_see(caller, record))
        .ok_or_else(|| ServerError::NotFound(format!("Approval request '{raw_id}' not found")))?;
    // A granted step whose cancel window has run out runs now.
    let record = settle_granted_step(state, tenant, &record, &now_timestamp())
        .await
        .unwrap_or(record);
    if record.is_pending() && is_past(record.expires_at.as_deref()) {
        return Ok(expire_record(state, tenant, &record).await.unwrap_or(record));
    }
    Ok(record)
}

// =============================================================================
// Expiry
// =============================================================================

/// Move a pending approval request, grant or policy that is past its
/// expiry to `Expired`, auditing it. An approval request's parked session is
/// released with a message saying nothing was approved, so the waiting
/// session observes the expiry (APR-AREQ2: the same lifecycle and resume as a
/// login request). Returns the updated record, or `None` if it was no longer
/// pending (another step won the race).
pub(crate) async fn expire_record(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
) -> Option<LoginRequestRecord> {
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let pending_grant = approval_document(record).ok().and_then(|d| d.pending_grant);
    let pending_policy = approval_document(record).ok().and_then(|d| d.pending_policy);
    let detail = record.expires_at.clone().map(|at| format!("expired at {at}"));
    let entry = audit_entry(ApprovalAuditEvent::Expired, None, None, detail);
    let updated = store
        .update_approval(record.id, |current, document| {
            if !current.is_pending() {
                return Err(ah_local_db::Error::generic(format!(
                    "Cannot transition login request in '{}' status",
                    current.status
                )));
            }
            push_audit(document, &entry)?;
            if current.kind == RequestKind::Approval {
                set_field(document, "pendingGrant", &serde_json::Value::Null)?;
                set_field(document, "pendingPolicy", &serde_json::Value::Null)?;
            }
            Ok(Some(DbStatus::Expired))
        })
        .await;
    let updated = match updated {
        Ok(updated) => updated,
        Err(error) => {
            warn!(request_id = %record.id, error = %error, "approval expiry: not applied");
            return None;
        }
    };
    if updated.kind == RequestKind::Approval {
        if approval_document(&updated).is_ok_and(|d| d.surface.is_some()) {
            retire_surface(state, tenant, &updated.id.0.to_string());
        }
        if let Some(pending) = &pending_grant {
            cancel_uses(
                state,
                tenant,
                &pending.grant_id,
                &pending.also_grant_ids,
                &updated.id.to_string(),
                "expired",
            )
            .await;
        }
        if let Some(pending) = &pending_policy {
            Box::pin(give_back_policy_uses(
                state,
                tenant,
                pending,
                &updated.id.to_string(),
            ))
            .await;
        }
        if let Some(session_id) = updated.session_id.as_deref() {
            let message = format!(
                "Approval request {} expired without a decision. The step was not approved; do not take it.",
                updated.id
            );
            release_session(
                state,
                session_id,
                pending_grant.is_some() || pending_policy.is_some(),
                Some(&message),
                &updated.id.to_string(),
            )
            .await;
        }
    }
    Some(updated)
}

// =============================================================================
// Raise
// =============================================================================

/// POST /api/v1/approval-requests
///
/// An agent (or a person on its behalf) raises an approval request for an
/// irreversible outward step (APR-AREQ1). The request carries the step's exact
/// content, the evidence, the category a decider must hold and an expiry. If a
/// capability grant of the session covers the step (APR-AREQ4) no person
/// decides it: with a cancel window of `0` the response is already `Completed`
/// and names the grant in `coveredBy`; with a window it stays `Pending` with a
/// `pendingGrant` saying when it runs, the session's inbox announces it, and a
/// person can cancel it until then.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests",
    request_body = CreateApprovalRequest,
    responses(
        (status = 200, description = "Raised: `Pending` for a person, or `Completed` (or `Pending` with `pendingGrant`) when the session's grants cover the step", body = ApprovalRequest),
        (status = 400, description = "Invalid category, step, surface or expiry", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "The caller may not raise a request for the named session or task", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "The named session does not exist", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn create_approval_request(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Json(body): Json<CreateApprovalRequest>,
) -> ServerResult<Json<ApprovalRequest>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = raise_approval(&state, &tenant, &caller, sdk.as_ref().map(|s| &s.0), body).await?;
    Ok(Json(
        Box::pin(with_policy_revision(
            &state,
            &tenant,
            &caller,
            request_response(&record)?,
        ))
        .await,
    ))
}

/// The session an approval request is raised for, and so whose capability
/// grants may cover it (APR-AREQ4: a grant is the session's own).
///
/// An agent's request belongs to the session its token was issued to; a body
/// naming another is ignored, and when the token carries none the body's
/// session is accepted only if it is a session of the token's task. An agent
/// credential with no task scope has nothing to check a session against, so it
/// cannot name one. A person may name any session: the decision is theirs.
/// A refused attempt is a `403`, audited, and stores and spends nothing.
pub(crate) async fn request_session(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    sdk: Option<&SdkAuthContext>,
    requested: Option<&String>,
) -> ServerResult<Option<String>> {
    let requested = requested.filter(|id| !id.trim().is_empty());
    let refuse = |reason: &str| {
        tracing::warn!(
            target: "ah_audit",
            event = "agent_session_refused",
            actor = %caller.id,
            session = requested.map(String::as_str).unwrap_or(""),
            reason,
            "an agent named a session that is not its own"
        );
        ServerError::Forbidden(reason.to_string())
    };
    let (Some(task), Some(sdk)) = (&caller.task_scope, sdk) else {
        if caller.kind == ApprovalActorKind::Agent && requested.is_some() {
            return Err(refuse(
                "an agent credential not scoped to a task cannot name a session",
            ));
        }
        return Ok(requested.cloned());
    };
    let Some(session) = sdk.session_id.as_ref().filter(|id| !id.trim().is_empty()).or(requested)
    else {
        return Ok(None);
    };
    if !crate::sdk_auth::session_belongs_to_task(state, tenant, session, task).await? {
        return Err(refuse("the session is not a session of this task"));
    }
    Ok(Some(session.clone()))
}

/// The task an approval request is raised under. An agent's request belongs to
/// the task its token is scoped to (a body naming another is ignored). An agent
/// credential with no task scope has no task of its own, so it cannot name one:
/// a request tagged with another task would appear in that task's agent's list.
/// A person may name any task. A refusal is a `403` and audited.
pub(crate) fn request_task(
    caller: &Caller,
    requested: Option<&String>,
) -> ServerResult<Option<String>> {
    let requested = requested.filter(|id| !id.trim().is_empty());
    match (&caller.task_scope, requested) {
        (Some(task), _) => Ok(Some(task.clone())),
        (None, Some(_)) if caller.kind == ApprovalActorKind::Agent => {
            let reason = "an agent credential not scoped to a task cannot name a task";
            tracing::warn!(
                target: "ah_audit",
                event = "agent_task_refused",
                actor = %caller.id,
                task = requested.map(String::as_str).unwrap_or(""),
                reason,
                "an agent named a task that is not its own"
            );
            Err(ServerError::Forbidden(reason.to_string()))
        }
        (None, requested) => Ok(requested.cloned()),
    }
}

/// Raise an approval request for `caller` (the body of
/// [`create_approval_request`], shared with the other server paths that take an
/// irreversible outward step, such as the first email to a new address). Applies
/// a covering capability grant of the session, and returns the stored request
/// after it.
pub(crate) async fn raise_approval(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    sdk: Option<&SdkAuthContext>,
    body: CreateApprovalRequest,
) -> ServerResult<LoginRequestRecord> {
    // Boxed, as the raising below is: inlined, the request body it carries
    // grows every caller's future past a test thread's stack
    // (`granted_step_waits_cancel_window`).
    Box::pin(raise_approval_with(
        state,
        tenant,
        caller,
        sdk,
        body,
        ApprovalExtras::default(),
    ))
    .await
}

/// What a server path that prepares a request itself adds to the document of
/// the request it raises: never anything the requester's body supplies.
#[derive(Debug, Default)]
pub(crate) struct ApprovalExtras {
    /// Categories a decider must hold besides the request's own.
    pub also_requires: Vec<RequestCategory>,
    /// The prepared compute order the request carries (FBAL-AREQ9).
    pub order: Option<PreparedOrder>,
}

/// [`raise_approval`] with the document extras of a request the server
/// prepared. A request that also requires another category is covered only
/// when the session holds a grant for every required category, each within its
/// limits (a lease: `pay` and `sign`); otherwise the person who holds every
/// required category decides it.
pub(crate) async fn raise_approval_with(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    sdk: Option<&SdkAuthContext>,
    body: CreateApprovalRequest,
    extras: ApprovalExtras,
) -> ServerResult<LoginRequestRecord> {
    // An agent's request belongs to the task and session its token is scoped
    // to; it cannot name another session and spend that session's grants.
    let session_id = request_session(state, tenant, caller, sdk, body.session_id.as_ref()).await?;
    let task_id = request_task(caller, body.task_id.as_ref())?;
    // Boxed: this future is awaited from long handler chains, and the check
    // above must not add its state to the stack of every caller's future.
    Box::pin(raise_approval_for_session_with(
        state, tenant, caller, session_id, task_id, body, extras,
    ))
    .await
}

/// [`raise_approval`] for a session the caller has already resolved with
/// [`request_session`] and the task with [`request_task`], or that the server
/// itself owns (a reminder raised under the session and task that own its
/// thread): `body.session_id` and `body.task_id` are ignored.
pub(crate) async fn raise_approval_for_session(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    session_id: Option<String>,
    task_id: Option<String>,
    body: CreateApprovalRequest,
) -> ServerResult<LoginRequestRecord> {
    Box::pin(raise_approval_for_session_with(
        state,
        tenant,
        caller,
        session_id,
        task_id,
        body,
        ApprovalExtras::default(),
    ))
    .await
}

/// [`raise_approval_for_session`] with the document extras of a request the
/// server prepared ([`raise_approval_with`]).
async fn raise_approval_for_session_with(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    session_id: Option<String>,
    task_id: Option<String>,
    body: CreateApprovalRequest,
    extras: ApprovalExtras,
) -> ServerResult<LoginRequestRecord> {
    let category = parse_category(&body.category)?;
    let expires_at = parse_expiry(&body.expires_at)?;
    // A site pack's version (its run, its promotion to the organization's
    // set, its publication) is raised only by Agent Harbor's own gates
    // (`handlers/site_pack_approvals.rs`), from the pack's bytes: a caller
    // could otherwise word a card for a hash it chose.
    if body.step.kind.gate_raised_category().is_some() {
        return Err(ServerError::BadRequest(format!(
            "a {} step is raised only by Agent Harbor's site-pack gates",
            serde_json::to_value(body.step.kind)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| "site pack".to_string())
        )));
    }

    // `renderedFromTemplate` is Agent Harbor's statement, never the caller's.
    // When the agent supplies template fields, the text is rendered here from
    // the workspace's approved template; text the agent wrote itself, even
    // under a template's name, stays free text and is never covered by a
    // template-limited grant (APR-AREQ4).
    // The step's workspace (APR-AREQ11): its templates, its policy.
    let workspace = match session_id.as_deref() {
        Some(session) => {
            Box::pin(crate::handlers::capability_policy::session_workspace(
                state.db.as_ref(),
                tenant,
                session,
            ))
            .await?
        }
        None => None,
    };
    let mut body = body;
    body.step.rendered_from_template = false;
    if let Some(values) = body.step.template_fields.clone() {
        render_step_from_template(state, tenant, workspace.as_deref(), &mut body.step, &values)
            .await?;
    }
    let step = &body.step;
    if step.summary.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "step.summary cannot be empty".to_string(),
        ));
    }
    if step.kind == ApprovalStepKind::Message {
        let has_text = step.text.as_deref().is_some_and(|text| !text.trim().is_empty());
        let has_recipient = step.counterparty.as_deref().is_some_and(|c| !c.trim().is_empty());
        if !has_text || !has_recipient {
            return Err(ServerError::BadRequest(
                "a message step needs its exact text and its recipient (step.text, step.counterparty)"
                    .to_string(),
            ));
        }
    }

    if let Some(surface) = &body.surface {
        validate_surface(surface, &body.step)?;
    }

    // The capability policy of the step's workspace (APR-AREQ9): a denied
    // step is refused and raises no request; an unattended one is settled by
    // the policy once the request exists.
    let verdict = Box::pin(crate::handlers::capability_policy::judge_step(
        state,
        tenant,
        session_id.as_deref(),
        workspace.as_deref(),
        category,
        &extras.also_requires,
        &body.step,
    ))
    .await?;
    if let Some(denied) = verdict.denied_error() {
        warn!(
            target: "ah_audit",
            event = "capability_denied",
            actor = %caller.id,
            session = session_id.as_deref().unwrap_or(""),
            reason = %denied,
            "a step the capability policy denies was refused"
        );
        return Err(denied);
    }

    let document = ApprovalDocument {
        category: category.as_str().to_string(),
        step: body.step.clone(),
        evidence: body.evidence.clone(),
        requested_by: Some(caller.id.clone()),
        surface: body.surface.clone(),
        decision: None,
        covered_by: None,
        pending_grant: None,
        pending_policy: None,
        also_requires: extras
            .also_requires
            .iter()
            .map(|category| category.as_str().to_string())
            .collect(),
        also_covered_by: Vec::new(),
        order: extras.order.clone().map(Box::new),
        audit: vec![audit_entry(
            ApprovalAuditEvent::Raised,
            Some(caller),
            None,
            None,
        )],
    };
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let record = store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::Approval,
            task_id,
            session_id,
            owner: Some(caller.id.clone()),
            approval: serde_json::to_value(&document)
                .map_err(|error| ServerError::BadRequest(error.to_string()))?,
            expires_at: Some(expires_at),
        })
        .await?;

    // The policy settles an unattended step within its entries' limits; a
    // step outside them goes to a person (or a grant), and says why.
    let mut record = record;
    let mut settled_by_policy = false;
    let request_id = record.id.0.to_string();
    match &verdict {
        crate::handlers::capability_policy::StepVerdict::Unattended(plan) => {
            match Box::pin(crate::handlers::capability_policy::reserve_plan(
                state,
                tenant,
                plan,
                &request_id,
                body.step.amount_minor,
            ))
            .await?
            {
                Ok(keys) => {
                    if let Some(updated) =
                        Box::pin(apply_policy(state, tenant, &record, plan, &keys)).await
                    {
                        record = updated;
                        settled_by_policy = true;
                    }
                }
                Err(why) => {
                    record = Box::pin(note_policy_outcome(state, tenant, &record, &why)).await;
                }
            }
        }
        crate::handlers::capability_policy::StepVerdict::Approval { outside: Some(why) } => {
            record = Box::pin(note_policy_outcome(state, tenant, &record, why)).await;
        }
        _ => {}
    }
    // A session's capabilities may cover the step, when they cover every
    // category it requires; a step without a session has no grants.
    if settled_by_policy {
        // Settled: no grant is spent on it.
    } else if let Some(session_id) = record.session_id.clone() {
        let request_id = record.id.0.to_string();
        if let Some(covered) = reserve_covers(
            state,
            tenant,
            &session_id,
            category,
            &extras.also_requires,
            &body.step,
            &request_id,
        )
        .await?
        {
            record = apply_cover(state, tenant, &record, &covered).await.unwrap_or(record);
        }
    }
    // The surface the person (or, for a payment a grant covered, Agent Harbor)
    // completes the step on: provisioned by the login request's surface
    // provider while it is needed, that is while the request waits for a
    // person, and after a grant completed a payment whose vault fill is still
    // to run.
    if let Some(surface) = &body.surface {
        let covered_payment = record.status == DbStatus::Completed
            && surface.payment_method.is_some()
            && approval_document(&record).is_ok_and(|d| settled_without_person(&d));
        if record.is_pending() || covered_payment {
            crate::handlers::login::maybe_auto_provision_approval_surface(
                state,
                &record.id.0.to_string(),
                tenant.org_id().as_str(),
                &surface.url,
            );
        }
    }
    Ok(record)
}

/// Validate the surface a request carries (APR-AREQ3, APR-AREQ5): an http(s)
/// page, a confirmation URL that is one too, and a payment method only for a
/// payment step that names the site the payment is made on, which the surface's
/// page must be on, since the vault fill is bound to that site.
fn validate_surface(surface: &ApprovalSurface, step: &ApprovalStep) -> ServerResult<()> {
    let page = ah_approval_surface::completion::parse_web_url(&surface.url)
        .map_err(|why| ServerError::BadRequest(format!("surface.url: {why}")))?;
    if let ah_rest_api_contract::ApprovalCompletion::PageUrlStartsWith { url } = &surface.completion
    {
        ah_approval_surface::completion::parse_web_url(url)
            .map_err(|why| ServerError::BadRequest(format!("surface.completion.url: {why}")))?;
    }
    let Some(method) = surface.payment_method.as_deref() else {
        return Ok(());
    };
    if !ah_approval_surface::payment::valid_method_id(method) {
        return Err(ServerError::BadRequest(format!(
            "surface.paymentMethod '{method}' is not a valid payment method id"
        )));
    }
    if step.kind != ApprovalStepKind::Payment {
        return Err(ServerError::BadRequest(
            "a payment method belongs to a payment step".to_string(),
        ));
    }
    let site = step.site.as_deref().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        ServerError::BadRequest(
            "a payment with a payment method must name the site it is made on (step.site)"
                .to_string(),
        )
    })?;
    let authority = ah_approval_surface::PaymentAuthority::for_site(site)
        .map_err(|why| ServerError::BadRequest(format!("step.site: {why}")))?;
    if page.host_str().map(str::to_ascii_lowercase).as_deref() != Some(authority.host()) {
        return Err(ServerError::BadRequest(
            "the surface opens on another site than the payment's (step.site)".to_string(),
        ));
    }
    Ok(())
}

/// Tear down a request's surface once the request is over: its browser, its
/// noVNC host and its registry entries. A request without a surface has
/// nothing to tear down.
pub(crate) fn retire_surface(state: &AppState, tenant: &TenantContext, request_id: &str) {
    // The person's confirmations of the request end with it, and dropping the
    // server's end of the debugging pipe ends the browser.
    state.person_credentials.revoke(tenant.org_id().as_str(), request_id);
    state.approval_surface_hosts.remove(request_id);
    let request_id = request_id.to_string();
    tokio::spawn(async move {
        crate::handlers::login::reap_login_surface(&request_id).await;
    });
}

/// Render a message step's text from the workspace's approved template and the
/// agent's field values, and mark it as rendered by Agent Harbor.
async fn render_step_from_template(
    state: &AppState,
    tenant: &TenantContext,
    workspace: Option<&str>,
    step: &mut ApprovalStep,
    values: &std::collections::BTreeMap<String, String>,
) -> ServerResult<()> {
    if step.kind != ApprovalStepKind::Message {
        return Err(ServerError::BadRequest(
            "templateFields apply to a message step only".to_string(),
        ));
    }
    if step.text.is_some() {
        return Err(ServerError::BadRequest(
            "a step rendered from a template carries no text of the agent's: send templateFields or text, not both"
                .to_string(),
        ));
    }
    let name = step.template.clone().filter(|name| !name.trim().is_empty()).ok_or_else(|| {
        ServerError::BadRequest(
            "templateFields need the template's name (step.template)".to_string(),
        )
    })?;
    let template =
        crate::handlers::session_capabilities::workspace_template(state, tenant, workspace, &name)
            .await?
            .ok_or_else(|| {
                ServerError::BadRequest(format!(
                    "'{name}' is not an approved template of the workspace policy"
                ))
            })?;
    let text = template.render(values).map_err(ServerError::BadRequest)?;
    step.text = Some(text);
    step.rendered_from_template = true;
    Ok(())
}

/// Carry out a cover reserved for `request`: a window of `0` completes it at
/// once, a longer window announces it and sets when it runs. The window is the
/// longest of the covering grants' ([`CoverSet::window_seconds`]). On failure
/// the request stays pending for a person (every reserved use is given back).
async fn apply_cover(
    state: &AppState,
    tenant: &TenantContext,
    request: &LoginRequestRecord,
    cover: &CoverSet,
) -> Option<LoginRequestRecord> {
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let request_id = request.id.0.to_string();
    let covered = &cover.primary;
    let window_seconds = cover.window_seconds();
    let also_grant_ids = cover.also_grant_ids();
    let grant_note = std::iter::once(covered)
        .chain(&cover.also)
        .map(|c| format!("capability {:?} of grant {}", c.capability, c.grant_id))
        .collect::<Vec<_>>()
        .join(" and ");
    let result = if window_seconds == 0 {
        let used = audit_entry(
            ApprovalAuditEvent::Used,
            None,
            None,
            Some(format!("{grant_note}, no cancel window")),
        );
        let decided_by = format!("capability-grant:{}", covered.grant_id);
        let grant_id = covered.grant_id.clone();
        store
            .update_approval(request.id, |current, document| {
                complete_on_grant(
                    current,
                    document,
                    &decided_by,
                    &grant_id,
                    &also_grant_ids,
                    &used,
                )
            })
            .await
    } else {
        let runs_at = timestamp(
            Utc::now()
                + chrono::Duration::seconds(i64::try_from(window_seconds).unwrap_or(i64::MAX / 2)),
        );
        let pending = PendingGrant {
            grant_id: covered.grant_id.clone(),
            capability: covered.capability,
            runs_at: runs_at.clone(),
            also_grant_ids: also_grant_ids.clone(),
        };
        let announced = audit_entry(
            ApprovalAuditEvent::Announced,
            None,
            None,
            Some(format!("{grant_note}; runs at {runs_at} unless cancelled")),
        );
        store
            .update_approval(request.id, |current, document| {
                if !current.is_pending() {
                    return Err(ah_local_db::Error::generic(
                        "Cannot transition: not pending",
                    ));
                }
                set_field(document, "pendingGrant", &pending)?;
                push_audit(document, &announced)?;
                Ok(None)
            })
            .await
    };
    match result {
        Ok(updated) => {
            if window_seconds > 0 {
                if let (Some(session_id), Ok(document)) =
                    (updated.session_id.as_deref(), approval_document(&updated))
                {
                    announce_to_session(state, session_id, &updated, &document, window_seconds)
                        .await;
                }
            }
            Some(updated)
        }
        Err(error) => {
            warn!(request_id = %request_id, error = %error, "a granted step could not be applied; a person must approve it");
            cancel_uses(
                state,
                tenant,
                &covered.grant_id,
                &also_grant_ids,
                &request_id,
                "could not be applied",
            )
            .await;
            None
        }
    }
}

/// Whether a completed request was settled without a person: by a grant, or
/// by the policy (APR-AREQ9). Agent Harbor then fills a payment's vault fields
/// itself.
pub(crate) fn settled_without_person(document: &ApprovalDocument) -> bool {
    document.covered_by.is_some()
        || document.decision.as_ref().is_some_and(|decision| {
            decision.settled_by() == ah_rest_api_contract::DecisionKind::Policy
        })
}

/// Record on `record` why the policy did not settle it (policy outcome
/// `limit_exceeded`, or APR-AREQ6 not met for a payment): it goes to a
/// person, or a grant.
async fn note_policy_outcome(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    why: &str,
) -> LoginRequestRecord {
    let entry = audit_entry(
        ApprovalAuditEvent::LimitExceeded,
        None,
        None,
        Some(format!("policy outcome {why}; a person decides")),
    );
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    match store
        .update_approval(record.id, |_current, document| {
            push_audit(document, &entry)?;
            Ok(None)
        })
        .await
    {
        Ok(updated) => updated,
        Err(error) => {
            warn!(request_id = %record.id, error = %error, "a policy outcome could not be audited");
            record.clone()
        }
    }
}

/// Complete `current` on the authority of the workspace policy: the decision
/// (`kind = policy`, the entry that decided), and the audit entry.
fn complete_on_policy(
    current: &LoginRequestRecord,
    document: &mut serde_json::Value,
    subject: &str,
    settlement: &ah_rest_api_contract::PolicySettlement,
    entry: &ApprovalAuditEntry,
) -> ah_local_db::Result<Option<DbStatus>> {
    if !current.is_pending() {
        return Err(ah_local_db::Error::generic(format!(
            "Cannot transition login request in '{}' status",
            current.status
        )));
    }
    let text = document
        .pointer("/step/text")
        .and_then(|text| text.as_str())
        .map(str::to_string);
    let decision = ApprovalDecisionRecord {
        outcome: ApprovalOutcome::Approved,
        decided_by: subject.to_string(),
        decided_at: now_timestamp(),
        approved_text: text,
        edited: false,
        reason: None,
        kind: Some(ah_rest_api_contract::DecisionKind::Policy),
        subject: Some(subject.to_string()),
        policy: Some(Box::new(settlement.clone())),
    };
    set_field(document, "decision", &decision)?;
    set_field(document, "pendingPolicy", &serde_json::Value::Null)?;
    push_audit(document, entry)?;
    Ok(Some(DbStatus::Completed))
}

/// Carry out a policy settlement of `request` (APR-AREQ9): a window of `0`
/// completes it at once (still recorded); a longer one announces it in the
/// inbox and sets when it runs. On failure the uses are given back and the
/// request stays pending for a person.
async fn apply_policy(
    state: &AppState,
    tenant: &TenantContext,
    request: &LoginRequestRecord,
    plan: &crate::handlers::capability_policy::PolicyPlan,
    keys: &[String],
) -> Option<LoginRequestRecord> {
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let request_id = request.id.0.to_string();
    let settlement = plan.settlement();
    let subject = plan.subject();
    let result = if plan.window_seconds == 0 {
        let entry = audit_entry(
            ApprovalAuditEvent::PolicySettled,
            None,
            None,
            Some(format!("{}; no cancel window", plan.note())),
        );
        store
            .update_approval(request.id, |current, document| {
                complete_on_policy(current, document, &subject, &settlement, &entry)
            })
            .await
    } else {
        let runs_at = timestamp(
            Utc::now()
                + chrono::Duration::seconds(
                    i64::try_from(plan.window_seconds).unwrap_or(i64::MAX / 2),
                ),
        );
        let pending = ah_rest_api_contract::PendingPolicy {
            policy_id: plan.policy_id.0.to_string(),
            settlement: settlement.clone(),
            capabilities: plan
                .items
                .iter()
                .map(|item| item.capability.name().to_string())
                .collect(),
            uses: keys.to_vec(),
            runs_at: runs_at.clone(),
        };
        let announced = audit_entry(
            ApprovalAuditEvent::PolicySettled,
            None,
            None,
            Some(format!(
                "{}; runs at {runs_at} unless cancelled",
                plan.note()
            )),
        );
        store
            .update_approval(request.id, |current, document| {
                if !current.is_pending() {
                    return Err(ah_local_db::Error::generic(
                        "Cannot transition: not pending",
                    ));
                }
                set_field(document, "pendingPolicy", &pending)?;
                push_audit(document, &announced)?;
                Ok(None)
            })
            .await
    };
    match result {
        Ok(updated) => {
            if plan.window_seconds > 0 {
                if let (Some(session_id), Ok(document)) =
                    (updated.session_id.as_deref(), approval_document(&updated))
                {
                    announce_to_session(
                        state,
                        session_id,
                        &updated,
                        &document,
                        plan.window_seconds,
                    )
                    .await;
                }
            }
            Some(updated)
        }
        Err(error) => {
            warn!(request_id = %request_id, error = %error, "a policy settlement could not be applied; a person must approve it");
            crate::handlers::capability_policy::give_back_uses(
                state,
                tenant,
                &plan.policy_id.0.to_string(),
                keys,
                &request_id,
            )
            .await;
            None
        }
    }
}

/// Give back the uses a step the policy settled recorded, when it is
/// cancelled, decided by a person, rejected, expired or withdrawn before it ran.
async fn give_back_policy_uses(
    state: &AppState,
    tenant: &TenantContext,
    pending: &ah_rest_api_contract::PendingPolicy,
    request_id: &str,
) {
    crate::handlers::capability_policy::give_back_uses(
        state,
        tenant,
        &pending.policy_id,
        &pending.uses,
        request_id,
    )
    .await;
}

/// A step the policy settled whose cancel window has run out (APR-AREQ10):
/// the effect is resolved again before the step runs. Still `unattended`, it
/// completes on the policy's authority; `approval`, it returns to a person
/// with nothing run; `denied`, it is rejected with "denied by policy,
/// revision N". `None`: nothing was due.
pub(crate) async fn settle_policy_step(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    now: &str,
) -> Option<LoginRequestRecord> {
    if record.kind != RequestKind::Approval || !record.is_pending() {
        return None;
    }
    let document = approval_document(record).ok()?;
    let pending = document.pending_policy.clone()?;
    if pending.runs_at.as_str() > now {
        return None;
    }
    let category = parse_category(&document.category).ok()?;
    let also: Vec<RequestCategory> = document
        .also_requires
        .iter()
        .filter_map(|raw| RequestCategory::parse(raw))
        .collect();
    let workspace = match record.session_id.as_deref() {
        Some(session) => crate::handlers::capability_policy::session_workspace(
            state.db.as_ref(),
            tenant,
            session,
        )
        .await
        .ok()?,
        None => None,
    };
    let verdict = crate::handlers::capability_policy::judge_step(
        state,
        tenant,
        record.session_id.as_deref(),
        workspace.as_deref(),
        category,
        &also,
        &document.step,
    )
    .await
    .ok()?;
    let request_id = record.id.0.to_string();
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let still_windowed = |stored: &serde_json::Value| {
        stored.get("pendingPolicy").is_some_and(|value| !value.is_null())
    };
    match verdict {
        crate::handlers::capability_policy::StepVerdict::Unattended(plan) => {
            let settlement = plan.settlement();
            let subject = plan.subject();
            let entry = audit_entry(
                ApprovalAuditEvent::Used,
                None,
                None,
                Some(format!(
                    "the cancel window ran out; the step runs. {}",
                    plan.note()
                )),
            );
            let updated = store
                .update_approval(record.id, |current, stored| {
                    // A person's decision or a cancellation that won the race
                    // cleared the window.
                    if !still_windowed(stored) {
                        return Err(ah_local_db::Error::generic(
                            "Cannot transition: window already settled",
                        ));
                    }
                    complete_on_policy(current, stored, &subject, &settlement, &entry)
                })
                .await
                .ok()?;
            if approval_document(&updated)
                .is_ok_and(|d| d.surface.as_ref().is_some_and(|s| s.payment_method.is_none()))
            {
                retire_surface(state, tenant, &updated.id.0.to_string());
            }
            if let (Some(session_id), Ok(document)) =
                (updated.session_id.as_deref(), approval_document(&updated))
            {
                let decision = document.decision.as_ref()?;
                let message = decision_message(&updated, &document, decision);
                release_session(state, session_id, true, Some(&message), &request_id).await;
            }
            Some(updated)
        }
        crate::handlers::capability_policy::StepVerdict::Denied { revision, .. } => {
            let updated = reject_by_policy(state, tenant, record, revision).await?;
            Some(updated)
        }
        crate::handlers::capability_policy::StepVerdict::Approval { .. } => {
            let revision = crate::handlers::capability_policy::policy_revision(
                state.db.as_ref(),
                tenant,
                workspace.as_deref(),
            )
            .await
            .unwrap_or(0);
            let entry = audit_entry(
                ApprovalAuditEvent::ReturnedToPerson,
                None,
                None,
                Some(format!(
                    "the cancel window ran out and the capability is no longer unattended under \
                     policy revision {revision}: nothing ran, a person decides"
                )),
            );
            let updated = store
                .update_approval(record.id, |current, stored| {
                    if !current.is_pending() || !still_windowed(stored) {
                        return Err(ah_local_db::Error::generic(
                            "Cannot transition: window already settled",
                        ));
                    }
                    set_field(stored, "pendingPolicy", &serde_json::Value::Null)?;
                    push_audit(stored, &entry)?;
                    Ok(None)
                })
                .await
                .ok()?;
            give_back_policy_uses(state, tenant, &pending, &request_id).await;
            Some(updated)
        }
    }
}

/// Reject a pending request whose capability the policy now denies
/// (APR-AREQ10), with the note "denied by policy, revision N": nothing is
/// sent, the uses it reserved are given back and its session is told.
pub(crate) async fn reject_by_policy(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    revision: u64,
) -> Option<LoginRequestRecord> {
    let document = approval_document(record).ok()?;
    let note = format!("denied by policy, revision {revision}");
    let decision = ApprovalDecisionRecord {
        outcome: ApprovalOutcome::Rejected,
        decided_by: format!("policy@{revision}"),
        decided_at: now_timestamp(),
        approved_text: None,
        edited: false,
        reason: Some(note.clone()),
        kind: Some(ah_rest_api_contract::DecisionKind::Policy),
        subject: None,
        policy: None,
    };
    let entry = audit_entry(ApprovalAuditEvent::Rejected, None, None, Some(note));
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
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
            set_field(stored, "pendingPolicy", &serde_json::Value::Null)?;
            push_audit(stored, &entry)?;
            Ok(Some(DbStatus::Completed))
        })
        .await
        .ok()?;
    let request_id = updated.id.0.to_string();
    if let Some(pending) = &document.pending_policy {
        give_back_policy_uses(state, tenant, pending, &request_id).await;
    }
    if let Some(pending) = &document.pending_grant {
        cancel_uses(
            state,
            tenant,
            &pending.grant_id,
            &pending.also_grant_ids,
            &request_id,
            "denied by policy",
        )
        .await;
    }
    if document.surface.is_some() {
        retire_surface(state, tenant, &request_id);
    }
    if let (Some(session_id), Ok(updated_document)) =
        (updated.session_id.as_deref(), approval_document(&updated))
    {
        if let Some(decision) = updated_document.decision.as_ref() {
            let message = decision_message(&updated, &updated_document, decision);
            release_session(
                state,
                session_id,
                document.pending_policy.is_some() || document.pending_grant.is_some(),
                Some(&message),
                &request_id,
            )
            .await;
        }
    }
    Some(updated)
}

/// After a policy change (APR-AREQ10): every pending request whose capability
/// the policy of its workspace now denies is rejected. A loosening settles
/// nothing already pending; a step in its cancel window is resolved again
/// when the window ends.
pub(crate) async fn after_policy_change(state: &AppState, tenant: &TenantContext) {
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let pending = match store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            status: Some(DbStatus::Pending),
            ..Default::default()
        })
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            warn!(error = %error, "after a policy change: pending requests could not be listed");
            return;
        }
    };
    for record in pending {
        let Ok(document) = approval_document(&record) else {
            continue;
        };
        let Ok(category) = parse_category(&document.category) else {
            continue;
        };
        let also: Vec<RequestCategory> = document
            .also_requires
            .iter()
            .filter_map(|raw| RequestCategory::parse(raw))
            .collect();
        let workspace = match record.session_id.as_deref() {
            Some(session) => crate::handlers::capability_policy::session_workspace(
                state.db.as_ref(),
                tenant,
                session,
            )
            .await
            .ok()
            .flatten(),
            None => None,
        };
        let Ok(verdict) = crate::handlers::capability_policy::judge_step(
            state,
            tenant,
            record.session_id.as_deref(),
            workspace.as_deref(),
            category,
            &also,
            &document.step,
        )
        .await
        else {
            continue;
        };
        if let crate::handlers::capability_policy::StepVerdict::Denied { revision, .. } = verdict {
            let _ = reject_by_policy(state, tenant, &record, revision).await;
        }
    }
}

/// Give back the uses a granted step reserved on its grant `grant_id` and on
/// the grants of the further categories it required (`also_grant_ids`), when
/// the step is cancelled, rejected, expired or could not be applied.
async fn cancel_uses(
    state: &AppState,
    tenant: &TenantContext,
    grant_id: &str,
    also_grant_ids: &[String],
    request_id: &str,
    detail: &str,
) {
    for id in std::iter::once(grant_id).chain(also_grant_ids.iter().map(String::as_str)) {
        cancel_use(state, tenant, id, request_id, detail).await;
    }
}

/// Complete `current` on the authority of its grants: the decision, the
/// covering grant (and those of the further categories it required), and the
/// audit entry; no pending window remains.
fn complete_on_grant(
    current: &LoginRequestRecord,
    document: &mut serde_json::Value,
    decided_by: &str,
    grant_id: &str,
    also_grant_ids: &[String],
    entry: &ApprovalAuditEntry,
) -> ah_local_db::Result<Option<DbStatus>> {
    if !current.is_pending() {
        return Err(ah_local_db::Error::generic(format!(
            "Cannot transition login request in '{}' status",
            current.status
        )));
    }
    let text = document
        .pointer("/step/text")
        .and_then(|text| text.as_str())
        .map(str::to_string);
    let decision = ApprovalDecisionRecord {
        outcome: ApprovalOutcome::Approved,
        decided_by: decided_by.to_string(),
        decided_at: now_timestamp(),
        approved_text: text,
        edited: false,
        reason: None,
        kind: Some(ah_rest_api_contract::DecisionKind::Grant),
        subject: None,
        policy: None,
    };
    set_field(document, "decision", &decision)?;
    set_field(document, "coveredBy", &grant_id)?;
    if !also_grant_ids.is_empty() {
        set_field(document, "alsoCoveredBy", &also_grant_ids)?;
    }
    set_field(document, "pendingGrant", &serde_json::Value::Null)?;
    push_audit(document, entry)?;
    Ok(Some(DbStatus::Completed))
}

/// Run a granted step whose cancel window has run out: complete it on the
/// grant's authority and resume the session that waits on it. `None`: nothing
/// was due (not pending, no window, not yet `now`).
pub(crate) async fn settle_granted_step(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    now: &str,
) -> Option<LoginRequestRecord> {
    if record.kind != RequestKind::Approval || !record.is_pending() {
        return None;
    }
    let document = approval_document(record).ok()?;
    let pending = document.pending_grant.clone()?;
    if pending.runs_at.as_str() > now {
        return None;
    }
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let used = audit_entry(
        ApprovalAuditEvent::Used,
        None,
        None,
        Some(format!(
            "the cancel window of grant {} ran out; the step runs",
            pending.grant_id
        )),
    );
    let decided_by = format!("capability-grant:{}", pending.grant_id);
    let updated = store
        .update_approval(record.id, |current, stored| {
            // Only the window still pending may run: a person's decision or a
            // cancellation that won the race cleared it.
            if stored.get("pendingGrant").is_none_or(|value| value.is_null()) {
                return Err(ah_local_db::Error::generic(
                    "Cannot transition: window already settled",
                ));
            }
            complete_on_grant(
                current,
                stored,
                &decided_by,
                &pending.grant_id,
                &pending.also_grant_ids,
                &used,
            )
        })
        .await
        .ok()?;
    // A surface of a payment the vault is to fill stays open for the fill; any
    // other surface ends with the request.
    if approval_document(&updated)
        .is_ok_and(|d| d.surface.as_ref().is_some_and(|s| s.payment_method.is_none()))
    {
        retire_surface(state, tenant, &updated.id.0.to_string());
    }
    if let (Some(session_id), Ok(document)) =
        (updated.session_id.as_deref(), approval_document(&updated))
    {
        let decision = document.decision.as_ref()?;
        let message = decision_message(&updated, &document, decision);
        release_session(
            state,
            session_id,
            true,
            Some(&message),
            &updated.id.to_string(),
        )
        .await;
    }
    Some(updated)
}

/// One pass over the granted steps whose cancel windows have run out, for the
/// periodic sweep (and tests that drive a deterministic `now`). Returns the ids
/// that ran. Tenant-scoped to the default tenant, as the expiry sweep is.
pub async fn run_granted_step_sweep_at(state: &AppState, now: String) -> Vec<String> {
    let tenant = TenantContext::default();
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let pending = match store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            status: Some(DbStatus::Pending),
            ..Default::default()
        })
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            warn!(error = %error, "granted-step sweep: list failed");
            return Vec::new();
        }
    };
    let mut ran = Vec::new();
    for record in pending {
        if let Some(done) = settle_granted_step(state, &tenant, &record, &now).await {
            ran.push(done.id.0.to_string());
        } else if let Some(done) = Box::pin(settle_policy_step(state, &tenant, &record, &now)).await
        {
            ran.push(done.id.0.to_string());
        }
    }
    ran
}

/// Announce a granted step in the session's inbox: it waits its cancel window
/// and a person can cancel it there. The inbox is a fold over the session's
/// events, so the announcement is the same `ApprovalRequired` event an agent's
/// own park emits.
async fn announce_to_session(
    state: &AppState,
    session_id: &str,
    record: &LoginRequestRecord,
    document: &ApprovalDocument,
    window_seconds: u64,
) {
    let summary = format!(
        "{} (runs in {} s unless you cancel it)",
        document.step.summary, window_seconds
    );
    let event = SessionEvent::approval_required(
        record.id.0.to_string(),
        document.category.clone(),
        summary,
        u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default(),
    );
    if let Err(error) = state.session_store.add_session_event(session_id, event).await {
        warn!(session_id, error = %error, "a granted step could not be announced in the inbox");
    }
}

/// Resume the session a request parked, with `message`. A step the server
/// announced itself (`announced`) also records the release the inbox folds on.
pub(crate) async fn release_session(
    state: &AppState,
    session_id: &str,
    announced: bool,
    message: Option<&str>,
    request_id: &str,
) {
    if announced {
        let event = SessionEvent::session_resumed(
            ah_rest_api_contract::SessionDeliverer::System,
            u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default(),
        );
        if let Err(error) = state.session_store.add_session_event(session_id, event).await {
            warn!(session_id, error = %error, "the release of an announced step could not be recorded");
        }
    }
    if let Some(message) = message {
        deliver_system_message_to_session(state, session_id, message, request_id).await;
    }
}

// =============================================================================
// Read
// =============================================================================

/// GET /api/v1/approval-requests
#[utoipa::path(
    get,
    path = "/api/v1/approval-requests",
    params(
        ("status" = Option<String>, Query, description = "Only requests in this status"),
        ("sessionId" = Option<String>, Query, description = "Only this session's requests")
    ),
    responses(
        (status = 200, description = "The approval requests the caller may see", body = ApprovalRequestList),
        (status = 400, description = "Unknown status filter", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn list_approval_requests(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Query(query): Query<ApprovalListQuery>,
) -> ServerResult<Json<ApprovalRequestList>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let records = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::Approval),
            status: parse_status_filter(query.status.as_ref())?,
            session_id: query.session_id.clone(),
            ..Default::default()
        })
        .await?;
    let mut items = Vec::new();
    for record in records {
        if !caller_may_see(&caller, &record) {
            continue;
        }
        let record = if record.is_pending() && is_past(record.expires_at.as_deref()) {
            expire_record(&state, &tenant, &record).await.unwrap_or(record)
        } else {
            record
        };
        items.push(request_response(&record)?);
    }
    let total = items.len() as i64;
    Ok(Json(ApprovalRequestList { items, total }))
}

/// GET /api/v1/approval-requests/{id}
///
/// The resource a requester without a session long-polls: `Pending` until a
/// person answers, then `Completed` with the decision, or `Expired` or
/// `Withdrawn`.
#[utoipa::path(
    get,
    path = "/api/v1/approval-requests/{id}",
    params(("id" = String, Path, description = "The approval request id")),
    responses(
        (status = 200, description = "The request, its decision once answered, and its audit trail", body = ApprovalRequest),
        (status = 400, description = "Malformed id", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, or one of another agent's task", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn get_approval_request(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ApprovalRequest>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    Ok(Json(
        Box::pin(with_policy_revision(
            &state,
            &tenant,
            &caller,
            request_response(&record)?,
        ))
        .await,
    ))
}

// =============================================================================
// Decide
// =============================================================================

/// Record a refused attempt on the request (it stays as it was) and answer
/// `403`.
pub(crate) async fn refuse(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    caller: &Caller,
    category: &str,
    reason: &str,
) -> ServerError {
    let entry = audit_entry(
        ApprovalAuditEvent::Refused,
        Some(caller),
        None,
        Some(reason.to_string()),
    );
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    if let Err(error) = store
        .update_approval(record.id, |_current, document| {
            push_audit(document, &entry)?;
            Ok(None)
        })
        .await
    {
        warn!(request_id = %record.id, error = %error, "approval refusal could not be audited");
    }
    tracing::warn!(
        target: "ah_audit",
        event = "approval_refused",
        request_id = %record.id,
        actor = %caller.id,
        category = category,
        reason = reason,
        "approval attempt refused"
    );
    ServerError::Forbidden(reason.to_string())
}

/// Whether a person credential may be granted now, or only one already given
/// is accepted ([`require_person_credential`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Confirmation<'a> {
    /// Ask the operating system to confirm the person when the UI credential
    /// holds no confirmation for the request yet; `purpose` completes the
    /// prompt's "Confirm it is you …" (deciding, opening the page of).
    Ask { purpose: &'a str },
    /// Accept only a confirmation given before (the heartbeat, the remote
    /// view, which cannot show a prompt to anyone).
    Existing,
}

/// The longest part of a request's summary shown in the operating system's
/// prompt.
const PROMPT_SUMMARY_CHARS: usize = 120;

/// Require the person credential of APR-AREQ6 for acting on `record`
/// (`crate::person_credential`): on a single-user daemon, the person's UI
/// credential on the request, holding an operating-system confirmation of the
/// person for this request, asked for now if `confirmation` allows it. A
/// refusal is a `403` naming APR-AREQ6; with [`Confirmation::Ask`] it is also
/// audited on the request (the person acted on it), otherwise only in the
/// audit log, so a viewer's retries do not grow the request's record.
///
/// A multi-tenant deployment has no UI credential and no person's operating
/// system to ask; there the person credential is a passkey assertion with
/// user verification bound to the request (`crate::person_passkey`), which
/// earned a confirmation for the credential this call carries.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn require_person_credential(
    state: &AppState,
    tenant: &TenantContext,
    record: &LoginRequestRecord,
    caller: &Caller,
    category: &str,
    headers: &HeaderMap,
    method: &Method,
    confirmation: Confirmation<'_>,
) -> ServerResult<()> {
    let request_id = record.id.0.to_string();
    let org = tenant.org_id().as_str().to_string();
    if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        // The hosted person credential: a passkey assertion with user
        // verification for this request, given with the credential this call
        // carries (`crate::person_passkey`). The server cannot prompt anyone
        // here, so `Ask` and `Existing` both accept only a confirmation the
        // person already gave.
        let refusal = match crate::person_passkey::hosted_person_credential(headers) {
            Some(credential) if state.person_credentials.holds(&org, &request_id, &credential) => {
                return Ok(());
            }
            Some(_) => format!(
                "acting on approval request {request_id} needs the person credential \
                 (APR-AREQ6): a passkey assertion with user verification bound to this request, \
                 given with this credential (POST /api/v1/person-passkeys/assertion/options with \
                 purpose approval_request and this requestId, then POST \
                 /api/v1/person-passkeys/assertion)"
            ),
            None => "acting on an approval request needs the person credential (APR-AREQ6): a \
                     passkey assertion with user verification; this request carried no \
                     credential"
                .to_string(),
        };
        return Err(match confirmation {
            Confirmation::Ask { .. } => {
                refuse(state, tenant, record, caller, category, &refusal).await
            }
            Confirmation::Existing => {
                tracing::warn!(
                    target: "ah_audit",
                    event = "person_credential_refused",
                    request_id = %request_id,
                    actor = %caller.id,
                    reason = %refusal,
                    "an approval surface was refused without the person credential"
                );
                ServerError::Forbidden(refusal)
            }
        });
    }
    let refusal = match crate::data_auth::person_ui_credential(state, headers, method) {
        None => {
            "acting on an approval request needs the person credential (APR-AREQ6): a signed-in \
                 Agent Harbor UI confirmed by the operating system; this request carried no UI \
                 credential"
                .to_string()
        }
        Some(credential) if state.person_credentials.holds(&org, &request_id, &credential) => {
            return Ok(());
        }
        Some(credential) => match confirmation {
            Confirmation::Existing => format!(
                "acting on approval request {request_id} needs the person credential (APR-AREQ6): \
                 the person has not confirmed it through the operating system from this UI"
            ),
            Confirmation::Ask { purpose } => {
                let summary: String = approval_document(record)
                    .map(|document| document.step.summary)
                    .unwrap_or_default()
                    .chars()
                    .take(PROMPT_SUMMARY_CHARS)
                    .collect();
                let reason = format!(
                    "confirm it is you {purpose} Agent Harbor approval request {request_id}: {summary}"
                );
                match state
                    .person_credentials
                    .confirm(&org, &request_id, &credential, &reason)
                    .await
                {
                    Ok(()) => {
                        tracing::info!(
                            target: "ah_audit",
                            event = "person_confirmed",
                            request_id = %request_id,
                            actor = %caller.id,
                            ui_credential = %credential.short(),
                            "the operating system confirmed the person for an approval request"
                        );
                        return Ok(());
                    }
                    Err(refusal) => refusal.0,
                }
            }
        },
    };
    match confirmation {
        Confirmation::Ask { .. } => {
            Err(refuse(state, tenant, record, caller, category, &refusal).await)
        }
        Confirmation::Existing => {
            tracing::warn!(
                target: "ah_audit",
                event = "person_credential_refused",
                request_id = %request_id,
                actor = %caller.id,
                reason = %refusal,
                "an approval surface was refused without the person credential"
            );
            Err(ServerError::Forbidden(refusal))
        }
    }
}

/// POST /api/v1/approval-requests/{id}/decision
///
/// A person holding the request's category approves it, edits a text step and
/// approves it, or rejects it with a reason. An agent's credential, or a person
/// without the grant, is refused and the attempt audited; the request stays
/// `Pending`. The decision is audited and delivered to the parked session
/// through `Session::deliver`, which resumes it.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests/{id}/decision",
    params(("id" = String, Path, description = "The approval request id")),
    request_body = ApprovalDecisionRequest,
    responses(
        (status = 200, description = "Decided; the parked session resumes with the decision", body = ApprovalRequest),
        (status = 400, description = "Malformed id, an edit of a step that is not text, or an invalid body", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent, a person without every category the request requires, or no person credential (APR-AREQ6)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The request is no longer pending", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn decide_approval_request(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ApprovalDecisionRequest>,
) -> ServerResult<Json<ApprovalRequest>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    let document = approval_document(&record)?;
    let category = decision_category(&document)?;

    // No agent approves a request it or another agent raised (APR-AREQ2).
    if caller.kind != ApprovalActorKind::Person {
        return Err(refuse(
            &state,
            &tenant,
            &record,
            &caller,
            &document.category,
            "an agent's credential cannot decide an approval request; a person holding the grant must",
        )
        .await);
    }
    // Only a person holding the named grant, and every further one the request
    // also requires (a lease needs legal.approve besides spend.approve), may
    // approve it.
    let mut required = vec![category];
    for extra in &document.also_requires {
        required.push(parse_category(extra)?);
    }
    let mut missing = None;
    for needed in &required {
        if !caller_holds(&state, &tenant, &principal, *needed).await {
            missing = Some(*needed);
            break;
        }
    }
    // A step the policy settled can also be cancelled in its window by a
    // policy admin: a person holding org.change in its workspace (APR-AREQ9).
    if missing.is_some()
        && document.pending_policy.is_some()
        && body.decision == ApprovalVerdict::Reject
    {
        let workspace = match record.session_id.as_deref() {
            Some(session) => {
                Box::pin(crate::handlers::capability_policy::session_workspace(
                    state.db.as_ref(),
                    &tenant,
                    session,
                ))
                .await?
            }
            None => None,
        };
        if Box::pin(crate::handlers::capability_policy::is_policy_admin(
            &state,
            &tenant,
            &principal,
            workspace.as_deref(),
        ))
        .await
        {
            missing = None;
        }
    }
    if let Some(missing) = missing {
        return Err(refuse(
            &state,
            &tenant,
            &record,
            &caller,
            &document.category,
            &format!("deciding this request needs the {} grant", missing.as_str()),
        )
        .await);
    }

    if !record.is_pending() {
        return Err(ServerError::Conflict(format!(
            "Cannot decide approval request in '{}' status",
            record.status
        )));
    }

    // What the decision says, validated before anything is written.
    let reason = body
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string);
    let (outcome, approved_text, edited, event) = match body.decision {
        ApprovalVerdict::Reject => {
            if body.edited_text.is_some() {
                return Err(ServerError::BadRequest(
                    "editedText applies to an approval, not a rejection".to_string(),
                ));
            }
            if reason.is_none() {
                return Err(ServerError::BadRequest(
                    "a rejection needs a reason".to_string(),
                ));
            }
            (
                ApprovalOutcome::Rejected,
                None,
                false,
                ApprovalAuditEvent::Rejected,
            )
        }
        ApprovalVerdict::Approve => match (&document.step.text, &body.edited_text) {
            (None, Some(_)) => {
                return Err(ServerError::BadRequest(
                    "only a step with text can be edited before it is approved".to_string(),
                ));
            }
            (Some(_), Some(edited)) if edited.trim().is_empty() => {
                return Err(ServerError::BadRequest(
                    "editedText cannot be empty".to_string(),
                ));
            }
            (Some(original), Some(edited)) => {
                let changed = edited != original;
                (
                    ApprovalOutcome::Approved,
                    Some(edited.clone()),
                    changed,
                    if changed {
                        ApprovalAuditEvent::EditedAndApproved
                    } else {
                        ApprovalAuditEvent::Approved
                    },
                )
            }
            (original, None) => (
                ApprovalOutcome::Approved,
                original.clone(),
                false,
                ApprovalAuditEvent::Approved,
            ),
        },
    };

    // Only the person decides, even on the agent's own host (APR-AREQ6): the
    // operating system confirms them, for this request, before anything is
    // written. Asked last, so nobody is prompted for a decision refused anyway.
    // A front-end the person enrolled decides instead with its platform's
    // signature over a challenge for this request and decision (APR-AREQ12).
    let front_end =
        match crate::handlers::approval_front_ends::FrontEndSignature::from_headers(&headers)? {
            Some(signed) => Some(
                crate::handlers::approval_front_ends::verify_decision(
                    &state,
                    &tenant,
                    &record,
                    &caller,
                    &document.category,
                    &body,
                    &signed,
                )
                .await?,
            ),
            None => {
                require_person_credential(
                    &state,
                    &tenant,
                    &record,
                    &caller,
                    &document.category,
                    &headers,
                    &Method::POST,
                    Confirmation::Ask {
                        purpose: "deciding",
                    },
                )
                .await?;
                None
            }
        };

    let decision = ApprovalDecisionRecord {
        outcome,
        decided_by: caller.id.clone(),
        decided_at: now_timestamp(),
        approved_text: approved_text.clone(),
        edited,
        reason: reason.clone(),
        kind: Some(ah_rest_api_contract::DecisionKind::Person),
        subject: None,
        policy: None,
    };
    // A front-end's decision names the front-end and the person who enrolled
    // it beside the reason.
    let detail = match (&front_end, &reason) {
        (Some((name, person)), Some(reason)) => Some(format!(
            "{reason} (through front-end {name}, enrolled by {person})"
        )),
        (Some((name, person)), None) => {
            Some(format!("through front-end {name}, enrolled by {person}"))
        }
        (None, reason) => reason.clone(),
    };
    let entry = audit_entry(event, Some(&caller), Some(&document.category), detail);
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
            // A person's answer ends a granted or settled step's cancel window.
            set_field(stored, "pendingGrant", &serde_json::Value::Null)?;
            set_field(stored, "pendingPolicy", &serde_json::Value::Null)?;
            push_audit(stored, &entry)?;
            Ok(Some(DbStatus::Completed))
        })
        .await
        .map_err(store_error)?;

    // A rejected granted step never runs: its use is given back.
    if let (Some(pending), ApprovalOutcome::Rejected) = (&document.pending_grant, outcome) {
        cancel_uses(
            &state,
            &tenant,
            &pending.grant_id,
            &pending.also_grant_ids,
            &updated.id.to_string(),
            "rejected",
        )
        .await;
    }
    // A person's answer in a policy settlement's window: the policy did not
    // settle it, so its uses no longer count.
    if let Some(pending) = &document.pending_policy {
        Box::pin(give_back_policy_uses(
            &state,
            &tenant,
            pending,
            &updated.id.to_string(),
        ))
        .await;
    }
    // The person's answer ends the surface, and their confirmation with it.
    if document.surface.is_some() {
        retire_surface(&state, &tenant, &updated.id.0.to_string());
    } else {
        state
            .person_credentials
            .revoke(tenant.org_id().as_str(), &updated.id.0.to_string());
    }
    // A reminder on a tracked email thread is the server's own message: it
    // leaves now when approved, and the session is told so instead of being
    // told to send it (it would be sent twice).
    let reminder_note = crate::email_correspondence::reminder_decided(
        &state,
        &tenant,
        &updated,
        outcome,
        reason.as_deref(),
    )
    .await;
    // Resume the parked session with the decision.
    if let Some(session_id) = updated.session_id.as_deref() {
        let message =
            reminder_note.unwrap_or_else(|| decision_message(&updated, &document, &decision));
        release_session(
            &state,
            session_id,
            document.pending_grant.is_some() || document.pending_policy.is_some(),
            Some(&message),
            &updated.id.to_string(),
        )
        .await;
    }
    Ok(Json(
        Box::pin(with_policy_revision(
            &state,
            &tenant,
            &caller,
            request_response(&updated)?,
        ))
        .await,
    ))
}

/// What the resumed agent is told.
fn decision_message(
    record: &LoginRequestRecord,
    document: &ApprovalDocument,
    decision: &ApprovalDecisionRecord,
) -> String {
    match decision.outcome {
        ApprovalOutcome::Rejected => format!(
            "Approval request {} was rejected: {}. Do not take this step: {}",
            record.id,
            decision.reason.as_deref().unwrap_or("no reason given"),
            document.step.summary
        ),
        ApprovalOutcome::Approved if document.surface.is_some() => {
            if settled_without_person(document) {
                // A payment grant or the workspace policy settled the step:
                // Agent Harbor fills it, the agent only asks.
                format!(
                    "Approval request {id} is settled by your payment grant or the workspace policy. Fill the payment on the prepared page with the `fill_payment` surface action (POST /api/v1/approval-requests/{id}/surface/actions); Agent Harbor fills the payment fields from the vault and you never see the details: {summary}",
                    id = record.id,
                    summary = document.step.summary
                )
            } else {
                format!(
                    "Approval request {id} was confirmed by a person: they completed this step on the prepared page. Do not repeat it, and do not type into its payment, identity or address fields: {summary}",
                    id = record.id,
                    summary = document.step.summary
                )
            }
        }
        ApprovalOutcome::Approved => {
            let mut message = format!(
                "Approval request {} was approved by a person. You may take this step: {}",
                record.id, document.step.summary
            );
            if let Some(text) = &decision.approved_text {
                message.push_str(if decision.edited {
                    "\nThe approver edited the text; send exactly this text:\n"
                } else {
                    "\nSend exactly this text:\n"
                });
                message.push_str(text);
            }
            message
        }
    }
}

// =============================================================================
// Withdraw
// =============================================================================

/// POST /api/v1/approval-requests/{id}/withdraw
///
/// The requester gives up on the step (or a person cancels it from the card).
/// The request becomes `Withdrawn` and is audited; a person's withdrawal also
/// releases the parked session with a message saying the step was not
/// approved, while the requester's own needs none.
#[utoipa::path(
    post,
    path = "/api/v1/approval-requests/{id}/withdraw",
    params(("id" = String, Path, description = "The approval request id")),
    request_body(content = Option<WithdrawApprovalRequest>, description = "Why, optionally"),
    responses(
        (status = 200, description = "Withdrawn (or, for a granted step in its window, cancelled); its reserved grant uses are given back", body = ApprovalRequest),
        (status = 400, description = "Malformed id", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such approval request, or one of another agent's task", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The request is no longer pending", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "approval-requests"
)]
pub async fn withdraw_approval_request(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<WithdrawApprovalRequest>>,
) -> ServerResult<Json<ApprovalRequest>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    let reason = body
        .and_then(|Json(body)| body.reason)
        .map(|reason| reason.trim().to_string())
        .filter(|reason| !reason.is_empty());
    let updated = withdraw_loaded(&state, &tenant, &caller, &record, reason).await?;
    Ok(Json(
        Box::pin(with_policy_revision(
            &state,
            &tenant,
            &caller,
            request_response(&updated)?,
        ))
        .await,
    ))
}

/// Withdraw the pending approval request `record` on behalf of `caller`: the
/// body of [`withdraw_approval_request`], shared with the server paths that
/// withdraw a request themselves (a reminder a reply made stale). Gives back
/// the use of a grant whose cancel window it cancels, and releases the parked
/// session as the route does. Returns the withdrawn record.
pub(crate) async fn withdraw_loaded(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    record: &LoginRequestRecord,
    reason: Option<String>,
) -> ServerResult<LoginRequestRecord> {
    // Cancelling a granted or settled step in its window is its own audit
    // event, noted "cancelled in the cancel window" (APR-AREQ9).
    let pending = approval_document(record)?.pending_grant;
    let pending_policy = approval_document(record)?.pending_policy;
    let reason = match (&pending_policy, reason) {
        (Some(_), Some(reason)) => Some(format!("cancelled in the cancel window: {reason}")),
        (Some(_), None) => Some("cancelled in the cancel window".to_string()),
        (None, reason) => reason,
    };
    let event = if pending.is_some() || pending_policy.is_some() {
        ApprovalAuditEvent::Cancelled
    } else {
        ApprovalAuditEvent::Withdrawn
    };
    let entry = audit_entry(event, Some(caller), None, reason);
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let updated = store
        .update_approval(record.id, |current, document| {
            if !current.is_pending() {
                return Err(ah_local_db::Error::generic(format!(
                    "Cannot transition login request in '{}' status",
                    current.status
                )));
            }
            set_field(document, "pendingGrant", &serde_json::Value::Null)?;
            set_field(document, "pendingPolicy", &serde_json::Value::Null)?;
            push_audit(document, &entry)?;
            Ok(Some(DbStatus::Withdrawn))
        })
        .await
        .map_err(store_error)?;
    if let Some(pending) = &pending {
        cancel_uses(
            state,
            tenant,
            &pending.grant_id,
            &pending.also_grant_ids,
            &updated.id.to_string(),
            "cancelled",
        )
        .await;
    }
    if let Some(pending) = &pending_policy {
        Box::pin(give_back_policy_uses(
            state,
            tenant,
            pending,
            &updated.id.to_string(),
        ))
        .await;
    }
    if approval_document(&updated).is_ok_and(|d| d.surface.is_some()) {
        retire_surface(state, tenant, &updated.id.0.to_string());
    }
    if let Some(session_id) = updated.session_id.as_deref() {
        // A person's withdrawal releases the parked session; the requester's own
        // needs no message. A step the server announced is released in the
        // inbox either way.
        let message = (caller.kind == ApprovalActorKind::Person).then(|| {
            format!(
                "Approval request {} was withdrawn by a person. The step was not approved; do not take it.",
                updated.id
            )
        });
        release_session(
            state,
            session_id,
            pending.is_some() || pending_policy.is_some(),
            message.as_deref(),
            &updated.id.to_string(),
        )
        .await;
    }
    Ok(updated)
}
