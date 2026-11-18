// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session capabilities (`specs/Interactive-Login-Requests.md` § Approval
//! requests and session capabilities, APR-AREQ4).
//!
//! The operator grants a session capabilities (solve captchas, message
//! approved counterparties, message new counterparties, accept offers, accept
//! transfer tokens, pay, sign), each with limits (caps per step and per
//! period, counterparties or payees, sites, message templates, an expiry) and a
//! cancel window. Nothing is granted by default. Two policy layers decide what
//! a session can hold: an organization policy caps what may be granted at all,
//! and a workspace policy sets the ceiling, the defaults for its sessions and
//! the capability profiles; a session is narrowed, or raised up to the ceiling,
//! by a grant of its own, which replaces the default for the capability.
//!
//! The records ride the durable request substrate (`login_requests`, row kinds
//! `capability_grant` and `capability_policy`): a grant's `Pending` is "in
//! force", `Withdrawn` is revoked and `Expired` is past its expiry, and every
//! use, refusal, change and revocation is an entry of the record's audit trail.
//! Granting needs a person holding the capability's Organizational-Context
//! category ([`Capability::category`]); changing a policy needs `org.change`;
//! an agent's credential does neither. A step a grant covers is not approved by
//! a person: it is announced in the inbox and waits its cancel window
//! ([`super::approvals`]).
//!
//! The payment capability is granted only where APR-AREQ6 is met (only the
//! person can decide a request or drive its surface,
//! [`crate::person_credential::apr_areq6_status`]): elsewhere a grant of it,
//! or a workspace default or profile that includes it, is refused and audited
//! with a message naming APR-AREQ6, a default is not applied, and a payment
//! grant recorded before covers nothing.
//!
//! Routes:
//! - GET  /api/v1/capability-policy                  - both policies
//! - PUT  /api/v1/capability-policy/{scope}          - set one (`org`, `workspace`)
//! - POST /api/v1/capability-grants                  - grant a session capabilities
//! - GET  /api/v1/capability-grants                  - list grants
//! - POST /api/v1/capability-grants/{id}/revoke      - revoke one

use super::approvals::{
    Caller, audit_entry, caller_holds, contract_status, is_past, now_timestamp, parse_id,
    parse_status_filter, push_audit, require_person, resolve_caller, set_field, store_error,
    timestamp,
};
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::{
    CreateApprovalRequestParams, LoginRequestFilter, LoginRequestRecord, LoginRequestStore,
    LoginStatus as DbStatus, RequestKind, TenantContext,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    ApprovalAuditEvent, ApprovalStep, ApprovalStepKind, Capability, CapabilityGrant,
    CapabilityGrantDocument, CapabilityGrantLinks, CapabilityGrantList, CapabilityGrantQuery,
    CapabilityPolicy, CapabilityPolicyBody, CapabilityPolicyDocument, CreateCapabilityGrants,
    GrantSpec, GrantUse, LoginStatus, MessageTemplate, PolicyScope, RevokeCapabilityGrant,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, Method},
};
use chrono::{DateTime, Duration, Utc};
use tracing::warn;

/// Serializes the materialization of workspace defaults into a session's own
/// grants, so two steps raised at once cannot each create the same default
/// (which would double its period budget).
static MATERIALIZE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// =============================================================================
// Policy
// =============================================================================

fn policy_document(record: &LoginRequestRecord) -> ServerResult<CapabilityPolicyDocument> {
    let value = record.approval.clone().ok_or_else(|| {
        ServerError::BadRequest(format!("policy record {} carries no document", record.id))
    })?;
    serde_json::from_value(value)
        .map_err(|error| ServerError::BadRequest(format!("malformed policy document: {error}")))
}

fn grant_document(record: &LoginRequestRecord) -> ServerResult<CapabilityGrantDocument> {
    let value = record.approval.clone().ok_or_else(|| {
        ServerError::BadRequest(format!("grant record {} carries no document", record.id))
    })?;
    serde_json::from_value(value)
        .map_err(|error| ServerError::BadRequest(format!("malformed grant document: {error}")))
}

/// The policy record of `scope`, if one was ever written.
async fn find_policy(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    scope: PolicyScope,
) -> ServerResult<Option<LoginRequestRecord>> {
    let store = LoginRequestStore::new(db, tenant);
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityPolicy),
            status: Some(DbStatus::Pending),
            ..Default::default()
        })
        .await?;
    for row in rows {
        if policy_document(&row).is_ok_and(|document| document.scope == scope) {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

/// The policy record of `scope`, created empty (an empty ceiling grants
/// nothing) when none exists, so a refusal always has a record to audit on.
async fn ensure_policy(
    state: &AppState,
    tenant: &TenantContext,
    scope: PolicyScope,
    actor: &Caller,
) -> ServerResult<LoginRequestRecord> {
    if let Some(row) = find_policy(state.db.as_ref(), tenant, scope).await? {
        return Ok(row);
    }
    let document = CapabilityPolicyDocument {
        scope,
        policy: CapabilityPolicyBody::default(),
        audit: Vec::new(),
    };
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    Ok(store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::CapabilityPolicy,
            task_id: None,
            session_id: None,
            owner: Some(actor.id.clone()),
            approval: serde_json::to_value(&document)
                .map_err(|error| ServerError::BadRequest(error.to_string()))?,
            expires_at: None,
        })
        .await?)
}

fn policy_response(record: &LoginRequestRecord) -> ServerResult<CapabilityPolicy> {
    let document = policy_document(record)?;
    Ok(CapabilityPolicy {
        scope: document.scope,
        policy: document.policy,
        audit: document.audit,
    })
}

/// GET /api/v1/capability-policy: the organization's cap and the workspace's
/// policy (a scope never written is served empty).
#[utoipa::path(
    get,
    path = "/api/v1/capability-policy",
    responses(
        (status = 200, description = "The organization's cap and the workspace's policy, in that order (a scope never written is served empty)", body = [CapabilityPolicy]),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn get_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
) -> ServerResult<Json<Vec<CapabilityPolicy>>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "capability policies are read by people, not agents",
    )?;
    let mut out = Vec::new();
    for scope in [PolicyScope::Org, PolicyScope::Workspace] {
        out.push(
            match find_policy(state.db.as_ref(), &tenant, scope).await? {
                Some(row) => policy_response(&row)?,
                None => CapabilityPolicy {
                    scope,
                    policy: CapabilityPolicyBody::default(),
                    audit: Vec::new(),
                },
            },
        );
    }
    Ok(Json(out))
}

fn parse_scope(raw: &str) -> ServerResult<PolicyScope> {
    match raw {
        "org" => Ok(PolicyScope::Org),
        "workspace" => Ok(PolicyScope::Workspace),
        other => Err(ServerError::BadRequest(format!(
            "policy scope must be 'org' or 'workspace'; got '{other}'"
        ))),
    }
}

/// The approved message template `name` of the workspace policy, if any.
pub(crate) async fn workspace_template(
    state: &AppState,
    tenant: &TenantContext,
    name: &str,
) -> ServerResult<Option<MessageTemplate>> {
    let Some(row) = find_policy(state.db.as_ref(), tenant, PolicyScope::Workspace).await? else {
        return Ok(None);
    };
    Ok(policy_document(&row)?.policy.templates.get(name).cloned())
}

/// PUT /api/v1/capability-policy/{scope}
///
/// A person holding `org.change` sets the ceiling, defaults and profiles of a
/// scope. The change is audited on the policy record. On a single-user daemon
/// it needs the person's UI credential (APR-AREQ6,
/// [`crate::person_credential::require_person_ui_credential`]). A default that pays
/// grants every new session the payment capability with no one asked, so it
/// needs the person, confirmed by the operating system
/// ([`crate::person_credential::require_person_for_payment`]).
#[utoipa::path(
    put,
    path = "/api/v1/capability-policy/{scope}",
    params(("scope" = String, Path, description = "`org` or `workspace`")),
    request_body = CapabilityPolicyBody,
    responses(
        (status = 200, description = "The policy as set, with its audit trail", body = CapabilityPolicy),
        (status = 400, description = "Unknown scope, a capability named twice in the ceiling, defaults or profiles in the organization policy, or an invalid spec or template", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential, no person credential (APR-AREQ6), no `org.change` grant, or a paying default or profile this deployment refuses", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
// One parameter per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn put_capability_policy(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(scope): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CapabilityPolicyBody>,
) -> ServerResult<Json<CapabilityPolicy>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "an agent's credential cannot change a capability policy",
    )?;
    // A policy sets what sessions may be granted and what every new session
    // holds: the person's, as a grant is (APR-AREQ6).
    if let Err(refusal) = crate::person_credential::require_person_ui_credential(
        &state,
        &headers,
        &Method::PUT,
        "changing a capability policy",
    ) {
        warn!(
            target: "ah_audit",
            event = "person_credential_refused",
            actor = %caller.id,
            reason = %refusal,
            "a capability policy change was refused without the person credential"
        );
        return Err(ServerError::Forbidden(refusal));
    }
    if !caller_holds(&state, &tenant, &principal, RequestCategory::OrgChange).await {
        return Err(ServerError::Forbidden(
            "changing a capability policy needs the org.change grant".to_string(),
        ));
    }
    let scope = parse_scope(&scope)?;
    let mut seen = std::collections::BTreeSet::new();
    for entry in &body.ceiling {
        if !seen.insert(entry.capability) {
            return Err(ServerError::BadRequest(format!(
                "the ceiling names {:?} twice",
                entry.capability
            )));
        }
    }
    if scope == PolicyScope::Org
        && (!body.defaults.is_empty() || !body.profiles.is_empty() || !body.templates.is_empty())
    {
        return Err(ServerError::BadRequest(
            "the organization policy only caps; defaults, profiles and templates belong to the workspace"
                .to_string(),
        ));
    }
    for (name, specs) in &body.profiles {
        if name.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "a profile needs a name".to_string(),
            ));
        }
        check_specs_shape(specs)?;
    }
    check_specs_shape(&body.defaults)?;
    // A default or a profile that pays would grant the payment capability to
    // sessions: refused, like a grant, where APR-AREQ6 is not met. A ceiling
    // only caps and may name it. A paying profile is granted only through
    // `create_capability_grants`, which asks for the person then; a paying
    // default is materialized for every new session with nobody asked, so the
    // person confirms it now (APR-AREQ6).
    let pays = |specs: &[GrantSpec]| {
        specs
            .iter()
            .find(|spec| spec.capability == Capability::Pay && !spec.deny)
            .cloned()
    };
    let paying =
        pays(&body.defaults).or_else(|| body.profiles.values().find_map(|specs| pays(specs)));
    if let Some(spec) = paying {
        if let Err(why) = crate::person_credential::apr_areq6_status(&state) {
            return Err(refuse_grant(
                &state,
                &tenant,
                &caller,
                &spec,
                &crate::person_credential::payment_refusal(&why),
            )
            .await);
        }
    }
    if let Some(spec) = pays(&body.defaults) {
        // Boxed: the prompt's future would otherwise sit inline in this
        // handler's, on a stack a debug build already runs near its end
        // (issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org).
        if let Err(refusal) = Box::pin(crate::person_credential::require_person_for_payment(
            &state,
            &headers,
            &Method::PUT,
            tenant.org_id().as_str(),
            &caller.id,
            "making the payment capability a default of every new Agent Harbor session",
        ))
        .await
        {
            return Err(refuse_grant(&state, &tenant, &caller, &spec, &refusal).await);
        }
    }
    for (name, template) in &body.templates {
        if name.trim().is_empty() {
            return Err(ServerError::BadRequest(
                "a template needs a name".to_string(),
            ));
        }
        template
            .fields()
            .and_then(|_| template.check_subject())
            .map_err(|why| ServerError::BadRequest(format!("template '{name}': {why}")))?;
    }

    let row = ensure_policy(&state, &tenant, scope, &caller).await?;
    let entry = audit_entry(
        ApprovalAuditEvent::PolicyChanged,
        Some(&caller),
        Some(RequestCategory::OrgChange.as_str()),
        None,
    );
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let updated = store
        .update_approval(row.id, |_current, document| {
            set_field(document, "ceiling", &body.ceiling)?;
            set_field(document, "defaults", &body.defaults)?;
            set_field(document, "profiles", &body.profiles)?;
            set_field(document, "templates", &body.templates)?;
            push_audit(document, &entry)?;
            Ok(None)
        })
        .await
        .map_err(store_error)?;
    Ok(Json(policy_response(&updated)?))
}

/// The shape rules of a list of specs: one per capability, a message-approved
/// spec that names its counterparties.
fn check_specs_shape(specs: &[GrantSpec]) -> ServerResult<()> {
    let mut seen = std::collections::BTreeSet::new();
    for spec in specs {
        if !seen.insert(spec.capability) {
            return Err(ServerError::BadRequest(format!(
                "{:?} is named twice in one set of grants",
                spec.capability
            )));
        }
        if !spec.deny
            && spec.capability == Capability::MessageApproved
            && spec.limits.counterparties.is_empty()
        {
            return Err(ServerError::BadRequest(
                "a grant to message approved counterparties names them".to_string(),
            ));
        }
    }
    Ok(())
}

// =============================================================================
// Ceilings
// =============================================================================

/// Resolve a spec's expiry to a store timestamp: its own, or `durationSeconds`
/// from `now`. A grant always ends.
fn resolve_expiry(spec: &GrantSpec, now: DateTime<Utc>) -> Result<String, String> {
    let at = match (&spec.expires_at, spec.duration_seconds) {
        (Some(raw), _) => DateTime::parse_from_rfc3339(raw.trim())
            .map_err(|error| format!("expiresAt is not ISO 8601: {error}"))?
            .with_timezone(&Utc),
        (None, Some(seconds)) => {
            now + Duration::seconds(
                i64::try_from(seconds).map_err(|_| "durationSeconds is too large".to_string())?,
            )
        }
        (None, None) => return Err("a grant needs an expiry (expiresAt or durationSeconds)".into()),
    };
    if at <= now {
        return Err("the grant's expiry is already past".into());
    }
    Ok(timestamp(at))
}

/// Whether `spec` stays within one policy's ceiling.
fn within_policy(
    spec: &GrantSpec,
    scope: PolicyScope,
    policy: &CapabilityPolicyBody,
    expires: &str,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let Some(entry) = policy.ceiling.iter().find(|entry| entry.capability == spec.capability)
    else {
        return Err(format!(
            "{:?} may not be granted under the {} policy",
            spec.capability,
            scope.as_str()
        ));
    };
    spec.limits
        .within(&entry.limits)
        .map_err(|why| format!("outside the {} ceiling: {why}", scope.as_str()))?;
    if let Some(min) = entry.min_cancel_window_seconds {
        if spec.window_seconds() < min {
            return Err(format!(
                "the {} policy needs a cancel window of at least {min} s",
                scope.as_str()
            ));
        }
    }
    if let Some(max) = entry.max_duration_seconds {
        let latest = now + Duration::seconds(i64::try_from(max).unwrap_or(i64::MAX / 2));
        if expires > timestamp(latest).as_str() {
            return Err(format!(
                "the {} policy limits a grant to {max} s from now",
                scope.as_str()
            ));
        }
    }
    Ok(())
}

/// Whether `spec` may be granted at all: within the workspace ceiling (no
/// workspace policy is an empty ceiling: nothing) and within the organization's
/// cap when it has one. Returns the resolved expiry.
async fn check_ceilings(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    spec: &GrantSpec,
) -> ServerResult<Result<String, String>> {
    let now = Utc::now();
    let expires = match resolve_expiry(spec, now) {
        Ok(expires) => expires,
        Err(why) => return Ok(Err(why)),
    };
    let workspace = match find_policy(db, tenant, PolicyScope::Workspace).await? {
        Some(row) => policy_document(&row)?.policy,
        None => CapabilityPolicyBody::default(),
    };
    if let Err(why) = within_policy(spec, PolicyScope::Workspace, &workspace, &expires, now) {
        return Ok(Err(why));
    }
    if let Some(row) = find_policy(db, tenant, PolicyScope::Org).await? {
        let org = policy_document(&row)?.policy;
        if let Err(why) = within_policy(spec, PolicyScope::Org, &org, &expires, now) {
            return Ok(Err(why));
        }
    }
    Ok(Ok(expires))
}

// =============================================================================
// Grants
// =============================================================================

fn grant_links(id: &str) -> CapabilityGrantLinks {
    let base = format!("/api/v1/capability-grants/{id}");
    CapabilityGrantLinks {
        self_link: base.clone(),
        revoke: format!("{base}/revoke"),
    }
}

fn grant_response(record: &LoginRequestRecord) -> ServerResult<CapabilityGrant> {
    let document = grant_document(record)?;
    let id = record.id.0.to_string();
    // A grant past its expiry is no longer in force even before the sweep
    // records it.
    let status = if record.is_pending() && is_past(record.expires_at.as_deref()) {
        LoginStatus::Expired
    } else {
        contract_status(record.status)
    };
    let mut spec = document.spec;
    spec.expires_at = record.expires_at.clone();
    spec.duration_seconds = None;
    Ok(CapabilityGrant {
        links: grant_links(&id),
        id,
        status,
        session_id: record.session_id.clone().unwrap_or_default(),
        spec,
        granted_by: document.granted_by,
        source: document.source,
        created_at: record.created_at.clone(),
        ended_at: record.completed_at.clone(),
        uses: document.uses,
        audit: document.audit,
    })
}

/// What a new grant record is made of.
struct NewGrant<'a> {
    session_id: &'a str,
    spec: &'a GrantSpec,
    expires_at: String,
    granted_by: &'a str,
    source: Option<&'a str>,
    actor: Option<&'a Caller>,
}

/// Create the grant record of `new.spec` for the session, first revoking the
/// session's older in-force grant of the same capability (a newer grant
/// narrows or raises it; it never stacks a second budget on it).
async fn create_grant(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    new: NewGrant<'_>,
) -> ServerResult<LoginRequestRecord> {
    let NewGrant {
        session_id,
        spec,
        expires_at,
        granted_by,
        source,
        actor,
    } = new;
    let store = LoginRequestStore::new(db, tenant);
    let older = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityGrant),
            status: Some(DbStatus::Pending),
            session_id: Some(session_id.to_string()),
            ..Default::default()
        })
        .await?;
    for row in older {
        let same = grant_document(&row).is_ok_and(|d| d.spec.capability == spec.capability);
        if !same {
            continue;
        }
        let entry = audit_entry(
            ApprovalAuditEvent::Revoked,
            actor,
            None,
            Some("superseded by a newer grant of the same capability".to_string()),
        );
        // Lost a race with another revocation: nothing to supersede.
        let _ = store
            .update_approval(row.id, |current, document| {
                if !current.is_pending() {
                    return Err(ah_local_db::Error::generic(
                        "Cannot transition: not pending",
                    ));
                }
                push_audit(document, &entry)?;
                Ok(Some(DbStatus::Withdrawn))
            })
            .await;
    }
    let mut stored = spec.clone();
    stored.expires_at = Some(expires_at.clone());
    stored.duration_seconds = None;
    let document = CapabilityGrantDocument {
        spec: stored,
        granted_by: granted_by.to_string(),
        source: source.map(str::to_string),
        uses: Vec::new(),
        audit: vec![audit_entry(
            ApprovalAuditEvent::Granted,
            actor,
            Some(spec.capability.category().as_str()),
            source.map(|source| format!("from {source}")),
        )],
    };
    Ok(store
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::CapabilityGrant,
            task_id: None,
            session_id: Some(session_id.to_string()),
            owner: Some(granted_by.to_string()),
            approval: serde_json::to_value(&document)
                .map_err(|error| ServerError::BadRequest(error.to_string()))?,
            expires_at: Some(expires_at),
        })
        .await?)
}

/// Record a refused grant on the workspace policy record and answer `403`.
async fn refuse_grant(
    state: &AppState,
    tenant: &TenantContext,
    caller: &Caller,
    spec: &GrantSpec,
    why: &str,
) -> ServerError {
    let entry = audit_entry(
        ApprovalAuditEvent::Refused,
        Some(caller),
        None,
        Some(format!("grant of {:?} refused: {why}", spec.capability)),
    );
    match ensure_policy(state, tenant, PolicyScope::Workspace, caller).await {
        Ok(row) => {
            let store = LoginRequestStore::new(state.db.as_ref(), tenant);
            if let Err(error) = store
                .update_approval(row.id, |_current, document| {
                    push_audit(document, &entry)?;
                    Ok(None)
                })
                .await
            {
                warn!(error = %error, "refused grant could not be audited");
            }
        }
        Err(error) => warn!(error = %error, "refused grant has no policy record to audit on"),
    }
    tracing::warn!(
        target: "ah_audit",
        event = "capability_grant_refused",
        actor = %caller.id,
        reason = why,
        "capability grant refused"
    );
    ServerError::Forbidden(why.to_string())
}

/// POST /api/v1/capability-grants
///
/// A person grants a session capabilities by profile name, explicitly, or both.
/// Each needs the person to hold the capability's category and must stay within
/// the ceilings of the organization and workspace policies; one that does not is
/// refused and audited, and nothing at all is granted. On a single-user daemon
/// every grant needs the person's UI credential
/// ([`crate::person_credential::require_person_ui_credential`]). Granting the payment
/// capability also needs the person, confirmed by the operating system each
/// time (APR-AREQ6, [`crate::person_credential::require_person_for_payment`]).
#[utoipa::path(
    post,
    path = "/api/v1/capability-grants",
    request_body = CreateCapabilityGrants,
    responses(
        (status = 200, description = "Every grant made, each within the ceilings of the organization and workspace policies", body = CapabilityGrantList),
        (status = 400, description = "Nothing to grant, an unknown profile, or an invalid spec", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "Refused and audited (nothing is granted): an agent's credential, no person credential (APR-AREQ6), a category the person does not hold, or a grant outside the ceilings", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "The named session does not exist", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn create_capability_grants(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateCapabilityGrants>,
) -> ServerResult<Json<CapabilityGrantList>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    if caller.kind != ah_rest_api_contract::ApprovalActorKind::Person {
        // The refusal of an agent is audited on the workspace policy record.
        let spec = body.grants.first().cloned().unwrap_or(GrantSpec {
            capability: Capability::Pay,
            limits: Default::default(),
            cancel_window_seconds: None,
            expires_at: None,
            duration_seconds: None,
            deny: false,
        });
        return Err(refuse_grant(
            &state,
            &tenant,
            &caller,
            &spec,
            "an agent's credential cannot grant a session capabilities",
        )
        .await);
    }
    // A grant lets the session take steps of its kind with nobody deciding
    // each: the person's, as a decision is (APR-AREQ6).
    if let Err(refusal) = crate::person_credential::require_person_ui_credential(
        &state,
        &headers,
        &Method::POST,
        "granting a session capabilities",
    ) {
        let spec = body.grants.first().cloned().unwrap_or(GrantSpec {
            capability: Capability::Pay,
            limits: Default::default(),
            cancel_window_seconds: None,
            expires_at: None,
            duration_seconds: None,
            deny: false,
        });
        return Err(refuse_grant(&state, &tenant, &caller, &spec, &refusal).await);
    }
    if state.session_store.get_session(&body.session_id).await?.is_none() {
        return Err(ServerError::SessionNotFound(body.session_id.clone()));
    }

    // The specs to grant: the profile's, then the explicit ones, which replace
    // the profile's grant of the same capability.
    let mut specs: Vec<(GrantSpec, Option<String>)> = Vec::new();
    if let Some(name) = &body.profile {
        let row = find_policy(state.db.as_ref(), &tenant, PolicyScope::Workspace).await?;
        let policy = match row {
            Some(row) => policy_document(&row)?.policy,
            None => CapabilityPolicyBody::default(),
        };
        let profile = policy.profiles.get(name).ok_or_else(|| {
            ServerError::BadRequest(format!("the workspace policy has no profile '{name}'"))
        })?;
        specs.extend(profile.iter().cloned().map(|spec| (spec, Some(format!("profile {name}")))));
    }
    check_specs_shape(&body.grants)?;
    for explicit in &body.grants {
        specs.retain(|(spec, _)| spec.capability != explicit.capability);
        specs.push((explicit.clone(), None));
    }
    if specs.is_empty() {
        return Err(ServerError::BadRequest("nothing to grant".to_string()));
    }

    // Check every one before creating any.
    let mut checked = Vec::new();
    for (spec, source) in &specs {
        let category = spec.capability.category();
        if !caller_holds(&state, &tenant, &principal, category).await {
            return Err(refuse_grant(
                &state,
                &tenant,
                &caller,
                spec,
                &format!(
                    "granting {:?} needs the {} grant",
                    spec.capability,
                    category.as_str()
                ),
            )
            .await);
        }
        // APR-AREQ6: until only the person can decide a request or drive its
        // surface on this deployment, no session may pay on its own.
        if spec.capability == Capability::Pay && !spec.deny {
            if let Err(why) = crate::person_credential::apr_areq6_status(&state) {
                return Err(refuse_grant(
                    &state,
                    &tenant,
                    &caller,
                    spec,
                    &crate::person_credential::payment_refusal(&why),
                )
                .await);
            }
        }
        if spec.deny {
            // A denial narrows a default away; it needs no ceiling and no expiry
            // beyond the session's default horizon.
            let expires = resolve_expiry(spec, Utc::now())
                .unwrap_or_else(|_| timestamp(Utc::now() + Duration::days(3650)));
            checked.push((spec, source, expires));
            continue;
        }
        match check_ceilings(state.db.as_ref(), &tenant, spec).await? {
            Ok(expires) => checked.push((spec, source, expires)),
            Err(why) => return Err(refuse_grant(&state, &tenant, &caller, spec, &why).await),
        }
    }
    // Only the person grants a session the payment capability (APR-AREQ6):
    // asked last, so nobody is prompted for a grant refused anyway.
    if let Some((spec, _, _)) = checked
        .iter()
        .find(|(spec, _, _)| spec.capability == Capability::Pay && !spec.deny)
    {
        // Boxed, as in `put_capability_policy`.
        if let Err(refusal) = Box::pin(crate::person_credential::require_person_for_payment(
            &state,
            &headers,
            &Method::POST,
            tenant.org_id().as_str(),
            &caller.id,
            &format!(
                "granting Agent Harbor session {} the payment capability",
                body.session_id
            ),
        ))
        .await
        {
            return Err(refuse_grant(&state, &tenant, &caller, spec, &refusal).await);
        }
    }

    let mut items = Vec::new();
    for (spec, source, expires) in checked {
        let record = create_grant(
            state.db.as_ref(),
            &tenant,
            NewGrant {
                session_id: &body.session_id,
                spec,
                expires_at: expires,
                granted_by: &caller.id,
                source: source.as_deref(),
                actor: Some(&caller),
            },
        )
        .await?;
        items.push(grant_response(&record)?);
    }
    let total = items.len() as i64;
    Ok(Json(CapabilityGrantList { items, total }))
}

/// GET /api/v1/capability-grants
///
/// The grants of the tenant, in force or not, with their uses and audit
/// trails, where a person can revoke them.
#[utoipa::path(
    get,
    path = "/api/v1/capability-grants",
    params(
        ("sessionId" = Option<String>, Query, description = "Only this session's grants"),
        ("status" = Option<String>, Query, description = "Only grants in this status")
    ),
    responses(
        (status = 200, description = "The tenant's grants, in force or not, with their uses and audit trails", body = CapabilityGrantList),
        (status = 400, description = "Unknown status filter", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn list_capability_grants(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Query(query): Query<CapabilityGrantQuery>,
) -> ServerResult<Json<CapabilityGrantList>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "capability grants are listed to people, not agents",
    )?;
    let wanted = parse_status_filter(query.status.as_ref())?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityGrant),
            session_id: query.session_id.clone(),
            ..Default::default()
        })
        .await?;
    let mut items = Vec::new();
    for row in rows {
        let response = grant_response(&row)?;
        if wanted.is_some_and(|wanted| contract_status(wanted) != response.status) {
            continue;
        }
        items.push(response);
    }
    let total = items.len() as i64;
    Ok(Json(CapabilityGrantList { items, total }))
}

/// POST /api/v1/capability-grants/{id}/revoke
///
/// A person holding the capability's category revokes the grant; from then on
/// its steps need an approval again.
#[utoipa::path(
    post,
    path = "/api/v1/capability-grants/{id}/revoke",
    params(("id" = String, Path, description = "The capability grant id")),
    request_body(content = Option<RevokeCapabilityGrant>, description = "Why, optionally"),
    responses(
        (status = 200, description = "Revoked; its steps need an approval again", body = CapabilityGrant),
        (status = 400, description = "Malformed id", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "An agent's credential, or a person without the capability's category", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such capability grant", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "The grant is no longer in force", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "capability-grants"
)]
pub async fn revoke_capability_grant(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<RevokeCapabilityGrant>>,
) -> ServerResult<Json<CapabilityGrant>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "an agent's credential cannot revoke a capability grant",
    )?;
    let numeric = parse_id(&id)?;
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let record = store
        .get(numeric)
        .await?
        .filter(|record| record.kind == RequestKind::CapabilityGrant)
        .ok_or_else(|| ServerError::NotFound(format!("Capability grant '{id}' not found")))?;
    let document = grant_document(&record)?;
    let category = document.spec.capability.category();
    if !caller_holds(&state, &tenant, &principal, category).await {
        return Err(ServerError::Forbidden(format!(
            "revoking this grant needs the {} grant",
            category.as_str()
        )));
    }
    let reason = body
        .and_then(|Json(body)| body.reason)
        .map(|reason| reason.trim().to_string())
        .filter(|reason| !reason.is_empty());
    let entry = audit_entry(
        ApprovalAuditEvent::Revoked,
        Some(&caller),
        Some(category.as_str()),
        reason,
    );
    let updated = store
        .update_approval(record.id, |current, stored| {
            if !current.is_pending() {
                return Err(ah_local_db::Error::generic(format!(
                    "Cannot transition login request in '{}' status",
                    current.status
                )));
            }
            push_audit(stored, &entry)?;
            Ok(Some(DbStatus::Withdrawn))
        })
        .await
        .map_err(store_error)?;
    Ok(Json(grant_response(&updated)?))
}

// =============================================================================
// Coverage: what a session may do alone
// =============================================================================

/// A step a grant covers, with the use reserved against it.
#[derive(Debug, Clone)]
pub(crate) struct Covered {
    /// The grant's record id.
    pub grant_id: String,
    /// The capability the step is taken under.
    pub capability: Capability,
    /// The grant's cancel window in seconds.
    pub window_seconds: u64,
}

/// Give `session_id` the workspace defaults it has not been given (or narrowed
/// away) yet: each becomes a grant record of the session's own, clamped to the
/// ceilings in force now, so its uses and period budget are tracked like any
/// grant. A capability the session has any grant record for, in force, revoked
/// or expired, is left alone: a revocation is not undone by a default.
///
/// `payments` is whether this deployment meets APR-AREQ6
/// ([`crate::person_credential::apr_areq6_status`]), which only a caller with
/// the server's state can tell; `None` (the browser host's captcha path) leaves
/// a paying default for a payment step to apply, which a later call that can
/// tell does.
async fn materialize_defaults(
    db: &ah_local_db::Database,
    tenant: &TenantContext,
    session_id: &str,
    payments: Option<&Result<(), String>>,
) -> ServerResult<()> {
    let Some(row) = find_policy(db, tenant, PolicyScope::Workspace).await? else {
        return Ok(());
    };
    let defaults = policy_document(&row)?.policy.defaults;
    if defaults.is_empty() {
        return Ok(());
    }
    let _guard = MATERIALIZE.lock().await;
    let store = LoginRequestStore::new(db, tenant);
    let existing = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityGrant),
            session_id: Some(session_id.to_string()),
            ..Default::default()
        })
        .await?;
    for spec in defaults.iter().filter(|spec| !spec.deny) {
        if spec.capability == Capability::Pay {
            match payments {
                Some(Ok(())) => {}
                Some(Err(why)) => {
                    warn!(
                        reason = %crate::person_credential::payment_refusal(why),
                        "workspace default not applied"
                    );
                    continue;
                }
                None => continue,
            }
        }
        let had = existing
            .iter()
            .any(|row| grant_document(row).is_ok_and(|d| d.spec.capability == spec.capability));
        if had {
            continue;
        }
        match check_ceilings(db, tenant, spec).await? {
            Ok(expires) => {
                create_grant(
                    db,
                    tenant,
                    NewGrant {
                        session_id,
                        spec,
                        expires_at: expires,
                        granted_by: "workspace-default",
                        source: Some("default"),
                        actor: None,
                    },
                )
                .await?;
            }
            Err(why) => warn!(
                capability = ?spec.capability,
                reason = %why,
                "workspace default not applied: outside the ceilings in force"
            ),
        }
    }
    Ok(())
}

/// Find a grant of `session_id` that covers `step` and reserve the step's use
/// against it. The reservation re-checks, inside the write, that the grant is
/// still in force and unexpired and that the step fits the period cap with the
/// uses already made, so a revocation or a second step racing this one is
/// decided by the record, not by this lookup. `None`: no grant covers the step
/// and a person must approve it.
pub(crate) async fn reserve_cover(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    category: RequestCategory,
    step: &ApprovalStep,
    request_id: &str,
) -> ServerResult<Option<Covered>> {
    let payments = crate::person_credential::apr_areq6_status(state);
    materialize_defaults(state.db.as_ref(), tenant, session_id, Some(&payments)).await?;
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityGrant),
            status: Some(DbStatus::Pending),
            session_id: Some(session_id.to_string()),
            ..Default::default()
        })
        .await?;
    // A payment grant recorded before this deployment stopped meeting
    // APR-AREQ6 (or before AQ9) covers nothing: the person pays.
    let payments_allowed = payments.is_ok();
    for row in rows {
        if is_past(row.expires_at.as_deref()) {
            continue;
        }
        let Ok(document) = grant_document(&row) else {
            continue;
        };
        let spec = &document.spec;
        if spec.deny
            || (spec.capability == Capability::Pay && !payments_allowed)
            || spec.capability.category() != category
            || document.spec.limits.covers(spec.capability, step).is_err()
        {
            continue;
        }
        let amount = step.amount_minor;
        let capability = spec.capability;
        let period = spec.limits.period_cap;
        let expires = row.expires_at.clone();
        let entry = audit_entry(
            ApprovalAuditEvent::Used,
            None,
            None,
            Some(format!("covered approval request {request_id}")),
        );
        let now = now_timestamp();
        let reserved = store
            .update_approval(row.id, |current, stored| {
                if !current.is_pending() || is_past(expires.as_deref()) {
                    return Err(ah_local_db::Error::generic(
                        "Cannot transition login request: grant no longer in force",
                    ));
                }
                let mut doc: CapabilityGrantDocument = serde_json::from_value(stored.clone())
                    .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
                if let (Some(cap), Some(amount)) = (period, amount) {
                    let cutoff = timestamp(
                        Utc::now()
                            - Duration::seconds(
                                i64::try_from(cap.window_seconds).unwrap_or(i64::MAX / 2),
                            ),
                    );
                    let spent: u64 = doc
                        .uses
                        .iter()
                        .filter(|u| !u.cancelled && u.at.as_str() >= cutoff.as_str())
                        .filter_map(|u| u.amount_minor)
                        .sum();
                    if spent.saturating_add(amount) > cap.max_minor {
                        return Err(ah_local_db::Error::generic(
                            "Cannot transition login request: the period cap is spent",
                        ));
                    }
                }
                doc.uses.push(GrantUse {
                    at: now.clone(),
                    request_id: request_id.to_string(),
                    amount_minor: amount,
                    cancelled: false,
                });
                set_field(stored, "uses", &doc.uses)?;
                push_audit(stored, &entry)?;
                Ok(None)
            })
            .await;
        if reserved.is_ok() {
            return Ok(Some(Covered {
                grant_id: row.id.0.to_string(),
                capability,
                window_seconds: document.spec.window_seconds(),
            }));
        }
    }
    Ok(None)
}

/// A step every required category of which a grant covers: the grant of the
/// request's own category, and one grant for each further category it also
/// requires, each with its use reserved.
#[derive(Debug, Clone)]
pub(crate) struct CoverSet {
    /// The grant of the request's own category (`pay` for an order): the one
    /// recorded as `coveredBy`, and the one a vault fill of the payment is
    /// authorized by.
    pub primary: Covered,
    /// The grants of the further categories (`sign` for a lease), in the order
    /// the request requires them.
    pub also: Vec<Covered>,
}

impl CoverSet {
    /// The cancel window the step waits: the longest of its grants', so no
    /// grant's window is cut short by another's.
    pub fn window_seconds(&self) -> u64 {
        self.also
            .iter()
            .map(|covered| covered.window_seconds)
            .fold(self.primary.window_seconds, u64::max)
    }

    /// The ids of the further grants.
    pub fn also_grant_ids(&self) -> Vec<String> {
        self.also.iter().map(|covered| covered.grant_id.clone()).collect()
    }
}

/// The step a grant of `category` judges when a request of `step` requires
/// that category: the step itself for the category it needs anyway
/// (APR-AREQ2), and, for `legal.approve` on any other step, signing the
/// contract of the same counterparty, site, amount and currency, so the `sign`
/// grant's counterparties, sites and caps decide it as they decide a contract
/// step. `None`: no capability covers that category for this step, and a
/// person decides. Retiring a machine is no step a request carries, so no
/// grant ever covers it (Fleet-Economics.md).
pub(crate) fn step_under_category(
    step: &ApprovalStep,
    category: RequestCategory,
) -> Option<ApprovalStep> {
    let own = Capability::covering(step.kind)
        .iter()
        .any(|capability| capability.category() == category);
    if own {
        return Some(step.clone());
    }
    match category {
        RequestCategory::LegalApprove => Some(ApprovalStep {
            kind: ApprovalStepKind::Contract,
            summary: format!("Sign: {}", step.summary),
            ..step.clone()
        }),
        _ => None,
    }
}

/// Find grants of `session_id` covering `step` under `category` and under each
/// of `also_requires`, and reserve a use against each ([`reserve_cover`]). The
/// step is covered only when every category is: a session holding `pay` alone
/// does not complete a lease, which needs `sign` too (FBAL-AREQ9,
/// Fleet-Economics.md). When one category is not covered, the uses already
/// reserved are given back and `None` says a person decides.
pub(crate) async fn reserve_covers(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    category: RequestCategory,
    also_requires: &[RequestCategory],
    step: &ApprovalStep,
    request_id: &str,
) -> ServerResult<Option<CoverSet>> {
    // Every category must have a step a grant can judge before any use is
    // reserved, so an uncoverable category reserves nothing.
    let mut also_steps = Vec::with_capacity(also_requires.len());
    for extra in also_requires {
        match step_under_category(step, *extra) {
            Some(extra_step) => also_steps.push((*extra, extra_step)),
            None => return Ok(None),
        }
    }
    let Some(primary) =
        reserve_cover(state, tenant, session_id, category, step, request_id).await?
    else {
        return Ok(None);
    };
    let mut set = CoverSet {
        primary,
        also: Vec::with_capacity(also_steps.len()),
    };
    for (extra, extra_step) in &also_steps {
        let reserved =
            reserve_cover(state, tenant, session_id, *extra, extra_step, request_id).await;
        match reserved {
            Ok(Some(covered)) => set.also.push(covered),
            outcome => {
                for covered in std::iter::once(&set.primary).chain(&set.also) {
                    cancel_use(
                        state,
                        tenant,
                        &covered.grant_id,
                        request_id,
                        &format!(
                            "not every required category is granted ({} is not)",
                            extra.as_str()
                        ),
                    )
                    .await;
                }
                outcome?;
                return Ok(None);
            }
        }
    }
    Ok(Some(set))
}

/// A granted step was cancelled, rejected, expired or withdrawn before it ran:
/// its use no longer counts against the grant's period cap, and the grant's
/// audit says so.
pub(crate) async fn cancel_use(
    state: &AppState,
    tenant: &TenantContext,
    grant_id: &str,
    request_id: &str,
    detail: &str,
) {
    let Ok(id) = parse_id(grant_id) else { return };
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let entry = audit_entry(
        ApprovalAuditEvent::Cancelled,
        None,
        None,
        Some(format!("approval request {request_id}: {detail}")),
    );
    if let Err(error) = store
        .update_approval(id, |_current, stored| {
            let mut uses: Vec<GrantUse> = stored
                .get("uses")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|error| ah_local_db::Error::generic(error.to_string()))?
                .unwrap_or_default();
            for used in uses.iter_mut().filter(|u| u.request_id == request_id) {
                used.cancelled = true;
            }
            set_field(stored, "uses", &uses)?;
            push_audit(stored, &entry)?;
            Ok(None)
        })
        .await
    {
        warn!(grant_id, error = %error, "a cancelled granted step could not be recorded on its grant");
    }
}

// =============================================================================
// Captcha solves (BRW-AREQ3)
// =============================================================================

/// What a session's grants say about solving a captcha on a site through a
/// solver provider (`specs/Browser-Automation/Browser-Command.md` § "Solving a
/// captcha").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptchaCover {
    /// Grant `grant_id` covers it; the use is recorded on the grant.
    Covered { grant_id: String },
    /// No grant of the session in force covers it: the person solves it.
    NotGranted,
    /// A covering grant has a cancel window. A captcha cannot wait for one
    /// (it expires in minutes and the page waits on it), so the person
    /// solves it; a grant meant for solving captchas sets
    /// `cancelWindowSeconds = 0`.
    HasCancelWindow {
        grant_id: String,
        window_seconds: u64,
    },
}

/// Find a grant of `session_id` in force that covers solving a captcha on
/// `site` (`solve_captcha`, its `sites` limit; [`ah_rest_api_contract::CapabilityLimits::covers`]
/// with a captcha step), and record the attempt `attempt_id` as a use of it,
/// with an audit entry, inside the write that re-checks the grant is still in
/// force. The workspace defaults the session has not been given yet first
/// become grant records of its own, as for any granted step
/// (`materialize_defaults`).
///
/// Called by the daemon's browser host (`ah browser` outside every sandbox)
/// with the session id the daemon gave it, never with one a session names,
/// over the daemon's own database.
///
/// A grant with an amount cap does not cover a solve: a captcha step states
/// no amount (its cost is known only after the provider answers), and the
/// provider's own monthly cap bounds the spend.
pub async fn reserve_captcha_cover(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    session_id: &str,
    site: &str,
    attempt_id: &str,
) -> ServerResult<CaptchaCover> {
    let step = ApprovalStep {
        kind: ah_rest_api_contract::ApprovalStepKind::Captcha,
        summary: format!("solve the captcha on {site}"),
        counterparty: None,
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details: Vec::new(),
        site: Some(site.to_string()),
        amount_minor: None,
        currency: None,
    };
    // The workspace defaults apply to a solve as to any granted step: they
    // become grant records of the session's own first.
    // Without the server's state this path cannot tell whether the
    // deployment meets APR-AREQ6, so a paying default waits for a payment
    // step (`reserve_cover`).
    materialize_defaults(database, tenant, session_id, None).await?;
    let store = LoginRequestStore::new(database, tenant);
    let rows = store
        .list(&LoginRequestFilter {
            kind: Some(RequestKind::CapabilityGrant),
            status: Some(DbStatus::Pending),
            session_id: Some(session_id.to_string()),
            ..Default::default()
        })
        .await?;
    let mut windowed = None;
    for row in rows {
        if is_past(row.expires_at.as_deref()) {
            continue;
        }
        let Ok(document) = grant_document(&row) else {
            continue;
        };
        let spec = &document.spec;
        if spec.deny
            || spec.capability != Capability::SolveCaptcha
            || spec.limits.covers(spec.capability, &step).is_err()
        {
            continue;
        }
        let grant_id = row.id.0.to_string();
        if spec.window_seconds() > 0 {
            if windowed.is_none() {
                windowed = Some(CaptchaCover::HasCancelWindow {
                    grant_id,
                    window_seconds: spec.window_seconds(),
                });
            }
            continue;
        }
        let expires = row.expires_at.clone();
        let entry = audit_entry(
            ApprovalAuditEvent::Used,
            None,
            None,
            Some(format!("captcha solve {attempt_id} on {site}")),
        );
        let now = now_timestamp();
        let reserved = store
            .update_approval(row.id, |current, stored| {
                if !current.is_pending() || is_past(expires.as_deref()) {
                    return Err(ah_local_db::Error::generic(
                        "Cannot transition login request: grant no longer in force",
                    ));
                }
                let mut uses: Vec<GrantUse> = stored
                    .get("uses")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|error| ah_local_db::Error::generic(error.to_string()))?
                    .unwrap_or_default();
                uses.push(GrantUse {
                    at: now.clone(),
                    request_id: attempt_id.to_string(),
                    amount_minor: None,
                    cancelled: false,
                });
                set_field(stored, "uses", &uses)?;
                push_audit(stored, &entry)?;
                Ok(None)
            })
            .await;
        if reserved.is_ok() {
            return Ok(CaptchaCover::Covered { grant_id });
        }
    }
    Ok(windowed.unwrap_or(CaptchaCover::NotGranted))
}

/// Add an entry to grant `grant_id`'s audit trail about captcha solve
/// `attempt_id` (its outcome: solved, failed, the cap reached). A failure to
/// write is logged; the solve's own audit event stands.
pub async fn audit_captcha_use(
    database: &ah_local_db::Database,
    tenant: &TenantContext,
    grant_id: &str,
    attempt_id: &str,
    detail: &str,
) {
    let Ok(id) = parse_id(grant_id) else { return };
    let store = LoginRequestStore::new(database, tenant);
    let entry = audit_entry(
        ApprovalAuditEvent::Used,
        None,
        None,
        Some(format!("captcha solve {attempt_id}: {detail}")),
    );
    if let Err(error) = store
        .update_approval(id, |_current, stored| {
            push_audit(stored, &entry)?;
            Ok(None)
        })
        .await
    {
        warn!(grant_id, error = %error, "a captcha solve could not be recorded on its grant");
    }
}
