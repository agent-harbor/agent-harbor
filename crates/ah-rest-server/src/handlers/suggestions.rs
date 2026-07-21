// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M9** — Moderated Driving (Suggest-and-Approve).
//!
//! The **proposal → approval → deliver** pipeline (`Session-Sharing.md`
//! §"Moderated Driving (Suggest-and-Approve)"), reusing the Delegated-Agent
//! draft-approval *pattern* and Notification Routing:
//!
//! - `POST /api/v1/sessions/{id}/suggestions` — a suggester submits a proposal.
//!   It is **not** delivered to the agent; it is persisted as a pending
//!   proposal (`session_suggestions`) and published to the approver(s) via
//!   Notification Routing (an inline card + inbox item). The suggester may be a
//!   share-token grantee (`?st=`) — including a drive grantee **capped at
//!   suggest** because they lack `task.steer` — or the tenant caller. When the
//!   grant's [`ApprovalPolicy`] and the suggester's org-context authority
//!   auto-approve (the answering-policy / autonomy-curve dial), the proposal is
//!   delivered immediately.
//! - `GET  /api/v1/sessions/{id}/suggestions` — an approver lists the pending
//!   queue (`?status=` filters).
//! - `POST /api/v1/sessions/{id}/suggestions/{sid}/approve` — approve, or
//!   **edit-and-approve** (`{editedBody}`) → deliver via [`Session::deliver`]
//!   with **nested attribution** `[from: X (suggested), approved by Y]`.
//! - `POST /api/v1/sessions/{id}/suggestions/{sid}/dismiss` — dismiss
//!   (`{reason?}`); never delivered.
//! - `POST /api/v1/sessions/{id}/suggestions/approve-batch` /
//!   `.../dismiss-batch` — batch resolve when proposals pile up.
//! - `POST /api/v1/sessions/{id}/messages` — the M3 cross-agent inbound seam:
//!   an **advisor** agent's `ah agent command message` (a `HoldForApproval`
//!   policy outcome) routes into this queue instead of reaching the agent
//!   directly; a plain (non-advisory, granted) peer message delivers directly.
//!
//! **Trust-elevation gate.** An un-approved proposal *never* enters the agent's
//! context. Only on approval does the message reach [`Session::deliver`], and it
//! is elevated to a `Trusted`, owner-vouched message at that point — so a
//! lower-trust audience carries no prompt-injection surface until a driver
//! elects to forward it.
//!
//! ## What is enforced vs. framework
//!
//! The queue, delivery, nested attribution, and audit are **real**. The
//! *effective authority* + *auto-approval* + the M3 messaging grant set are
//! derived from the resolved principal (+ the workspace `.ah/org/org.toml`)
//! through [`crate::grantee_resolver::GranteeResolver`] — the same server-side
//! seam `sharing.rs` uses. There is NO request-header authority seam: a client
//! cannot self-certify that it is authenticated / bound / holds `task.steer` or
//! any request-category grant. The *decisions* those inputs feed
//! ([`effective_capability`], [`resolve_auto_approval`], [`evaluate_message_policy`])
//! are unchanged pure logic; only their INPUT source is the resolver. The only
//! headers still read are `x-ah-user-id` / `x-ah-approver-name`, and only for
//! attribution (the actor / approver display name).

use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, FsOperation, NewSessionSuggestion,
    SessionSuggestionRecord, SessionSuggestionStore, ShareGrantRecord, ShareGrantStore,
    TenantContext, TenantId,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::sharing::{ApprovalPolicy, ShareMode, effective_capability};
use ah_rest_api_contract::suggestions::{
    ApproveSuggestionRequest, AutoApprovalDecision, BatchFailure, BatchResolveRequest,
    BatchResolveResponse, DismissSuggestionRequest, ListSuggestionsResponse,
    ResolveSuggestionResponse, SubmitSuggestionRequest, SubmitSuggestionResponse,
    SuggesterAuthority, Suggestion, SuggestionStatus, resolve_auto_approval,
};
use ah_rest_api_contract::{
    ContextInjectionTag, MessagePolicyInput, Participant, ParticipantKind, ParticipantOrigin,
    ParticipantState, ParticipantTransition, ParticipantTrust, PolicyDecision, RecipientClass,
    SessionEvent, SessionRoster, evaluate_message_policy, render_join_announcement,
    render_suggestion_delivery, suggestion_framing_marker,
};
use ah_running_agent::SessionDeliverer;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use std::collections::HashMap;

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::{load_session_events, require_tenant_session};
use crate::middleware::tenant::RequestPrincipal;
use crate::session_delivery::deliver_to_session_as;
use crate::state::AppState;

// ── Attribution headers (authorization is resolved server-side) ──────────────
//
// Authority is derived from the resolved principal + `.ah/org/org.toml` via
// `state.grantee_resolver`; NO request header influences an authorization
// decision. The two headers below are attribution-only.

/// The acting user (`ah_user_id`) — the actor / suggester attribution fallback
/// when no authenticated principal is present.
const HDR_USER_ID: &str = "x-ah-user-id";
/// The approver's display name for the nested attribution header (`approved by
/// <name>`). Defaults to the approver's user id, or `owner`.
const HDR_APPROVER_NAME: &str = "x-ah-approver-name";

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_millis() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn tenant_ctx_for(tenant_id: &str) -> TenantContext {
    match TenantId::new(tenant_id.to_string()) {
        Ok(id) => TenantContext::new(id),
        Err(_) => TenantContext::default(),
    }
}

fn parse_scope(tag: &str) -> ah_rest_api_contract::sharing::ShareScope {
    use ah_rest_api_contract::sharing::ShareScope;
    match tag {
        "anyone_with_link" => ShareScope::AnyoneWithLink,
        "signed_in" => ShareScope::SignedIn,
        _ => ShareScope::OrgMembers,
    }
}

// ── Conversions ──────────────────────────────────────────────────────────────

fn record_to_contract(rec: SessionSuggestionRecord) -> Suggestion {
    Suggestion {
        id: rec.id,
        session_id: rec.session_id,
        suggester_id: rec.suggester_id,
        suggester_kind: rec.suggester_kind,
        suggester_display: rec.suggester_display,
        body: rec.body,
        category: rec.category,
        status: SuggestionStatus::parse(&rec.status).unwrap_or(SuggestionStatus::Pending),
        edited_body: rec.edited_body,
        decided_by: rec.decided_by,
        reason: rec.reason,
        created_at: rec.created_at,
    }
}

/// Rebuild the suggester [`Participant`] from a persisted proposal. On delivery
/// the suggester is elevated to `Trusted` — the approval *is* the trust-elevation
/// gate — but the recorded kind/display are preserved.
fn suggester_participant(rec: &SessionSuggestionRecord, elevated: bool) -> Participant {
    let kind =
        ParticipantKind::from_wire(&rec.suggester_kind).unwrap_or(ParticipantKind::Collaborator);
    // The approval elevates the suggester to Trusted (the trust-elevation gate);
    // otherwise the recorded submit-time trust is preserved.
    let trust = if elevated || rec.suggester_trust == "trusted" {
        ParticipantTrust::Trusted
    } else {
        ParticipantTrust::Untrusted
    };
    Participant {
        participant_id: rec.suggester_id.clone(),
        kind,
        display_name: rec.suggester_display.clone(),
        ah_user_id: Some(rec.suggester_id.clone()),
        trust,
        origin: ParticipantOrigin::default(),
    }
}

// ── Audit ────────────────────────────────────────────────────────────────────

/// Record a moderated-driving lifecycle event (submit / approve / dismiss /
/// auto_approve). Records the actor plus, on a resolution, the originator and
/// editor in the details (`Session-Sharing.md` §"Attribution + audit": approver,
/// editor, and originator recorded).
#[allow(clippy::too_many_arguments)]
async fn audit_suggestion(
    state: &AppState,
    tenant_ctx: &TenantContext,
    action: &str,
    session_id: &str,
    suggestion_id: &str,
    actor: Option<&str>,
    mut details: serde_json::Value,
    allowed: bool,
) {
    if let Some(obj) = details.as_object_mut() {
        if let Some(actor) = actor {
            obj.entry("actor")
                .or_insert_with(|| serde_json::Value::String(actor.to_string()));
        }
        // Session-Sharing M11 cross-mode audit: every share-lifecycle record
        // (including suggest / approve / dismiss) names the origin the link was
        // served from, matching the mint/open/view/drive/downgrade/revoke records.
        obj.entry("origin").or_insert_with(|| {
            ah_rest_api_contract::sharing::resolve_origins(
                state.config.public_base_url.as_deref(),
                state.config.sharing.share_base_url.as_deref(),
                state.server_port.unwrap_or_else(|| state.config.bind_addr.port()),
            )
            .ok()
            .map(|o| serde_json::Value::String(o.share_origin().as_str().to_string()))
            .unwrap_or(serde_json::Value::Null)
        });
    }
    let store = AuditEventStore::new(state.db.pool(), tenant_ctx);
    let event_type = match action {
        "suggest:dismiss" if !allowed => AuditEventType::AuthzFailure,
        _ => AuditEventType::ApiAccess,
    };
    let params = CreateAuditEventParams {
        session_id: Some(session_id.to_string()),
        timestamp: now_secs(),
        event_type,
        path: format!("{action}:{suggestion_id}"),
        operation: FsOperation::Other(action.to_string()),
        pid: 0,
        allowed,
        reason: None,
        details: Some(details),
    };
    if let Err(err) = store.create(&params).await {
        tracing::warn!(error = %err, action, "failed to record suggestion audit event");
    }
}

// ── Token / authority resolution ─────────────────────────────────────────────

/// Resolve a `?st=` share token that authorizes at least `suggest` for
/// `session_id`. Returns the grant record. Fail-closed via the M6 primitives.
async fn resolve_suggest_token(
    state: &AppState,
    session_id: &str,
    token: &str,
) -> ServerResult<ShareGrantRecord> {
    use ah_rest_api_contract::sharing::{TokenClaims, authorize_token};
    let store = ShareGrantStore::new(state.db.pool());
    let rec = store
        .get_by_token(token)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to resolve share token: {e}")))?
        .ok_or_else(|| ServerError::Forbidden("invalid share token".to_string()))?;
    let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);
    let claims = TokenClaims {
        session_id: &rec.session_id,
        mode: granted_mode,
        scope: parse_scope(&rec.scope),
        expires_at: rec.expires_at,
        revoked_at: rec.revoked_at,
    };
    // A suggest OR drive token authorizes suggesting; a bare view token does not.
    authorize_token(&claims, session_id, ShareMode::Suggest, now_secs()).map_err(|_| {
        ServerError::Forbidden(
            "this share token does not authorize suggesting (needs suggest or drive)".to_string(),
        )
    })?;
    Ok(rec)
}

/// The suggester identity + authority + governing approval policy, resolved from
/// the request (a share token grantee, or the tenant caller).
struct ResolvedSuggester {
    id: String,
    display: String,
    kind: ParticipantKind,
    trust: ParticipantTrust,
    grant_id: Option<String>,
    approval_policy: Option<ApprovalPolicy>,
    authority: SuggesterAuthority,
    grant_tenant: TenantContext,
}

#[allow(clippy::too_many_arguments)]
async fn resolve_suggester(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    principal: &RequestPrincipal,
    headers: &HeaderMap,
    params: &HashMap<String, String>,
    category: RequestCategory,
    display_override: Option<&str>,
) -> ServerResult<ResolvedSuggester> {
    // The suggester's authenticated / bound / holds-grant authority is derived
    // from the resolved principal (+ the workspace `.ah/org/org.toml`) through the
    // same `state.grantee_resolver` that `sharing.rs` uses — NEVER from a request
    // header. `holds_grant` is bound to the PROPOSAL's request `category`, so a
    // role holding `product.decision` carries decision authority on a product
    // proposal but a contributor's thumbs-up is only sentiment. The only header
    // read is `x-ah-user-id`, and only for the suggester's attribution id.
    let header_user_id = header_str(headers, HDR_USER_ID).map(str::to_string);
    let project = principal.0.as_ref().and_then(|c| c.project_id.as_deref());

    if let Some(token) = params.get("st") {
        // Share-token suggester (a suggest grantee, or a drive grantee capped at
        // suggest). Suggesting is never anonymous.
        let rec = resolve_suggest_token(state, session_id, token).await?;
        let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);
        let grant_tenant = tenant_ctx_for(&rec.tenant_id);

        // Resolve the grantee's org-context authority against the session's
        // workspace root (the same seam S2 used in `sharing.rs`).
        let internal = require_tenant_session(state, &grant_tenant, session_id).await?;
        let workspace_root = std::path::Path::new(internal.session.workspace.mount_path.as_str());
        let (_, authority) = state
            .grantee_resolver
            .resolve(
                principal.0.as_ref(),
                &grant_tenant,
                project,
                Some(workspace_root),
            )
            .await;

        // A suggest OR drive grantee must clear at least `suggest`; an
        // unauthenticated grantee caps at view and cannot suggest.
        let effective = effective_capability(granted_mode, authority.to_org_authority());
        if effective == ShareMode::View {
            return Err(ServerError::Forbidden(
                "suggesting requires an authenticated grantee (suggest is never anonymous)"
                    .to_string(),
            ));
        }
        let suggester_authority = authority.to_suggester_authority(category);
        let id = header_user_id
            .or_else(|| principal.0.as_ref().map(|c| c.sub.clone()))
            .ok_or_else(|| {
                ServerError::Forbidden(
                    "suggesting requires an authenticated grantee (no bound identity on the request)"
                        .to_string(),
                )
            })?;
        let trust = if suggester_authority.bound_identity {
            ParticipantTrust::Trusted
        } else {
            ParticipantTrust::Untrusted
        };
        Ok(ResolvedSuggester {
            display: display_override.map(str::to_string).unwrap_or_else(|| id.clone()),
            id,
            kind: ParticipantKind::Collaborator,
            trust,
            grant_id: Some(rec.id.clone()),
            approval_policy: rec.approval_policy.as_deref().and_then(ApprovalPolicy::parse),
            authority: suggester_authority,
            grant_tenant,
        })
    } else {
        // Tenant caller (owner / advisor via internal credential).
        let internal = require_tenant_session(state, tenant_ctx, session_id).await?;
        let workspace_root = std::path::Path::new(internal.session.workspace.mount_path.as_str());
        let (_, authority) = state
            .grantee_resolver
            .resolve(
                principal.0.as_ref(),
                tenant_ctx,
                project,
                Some(workspace_root),
            )
            .await;
        let suggester_authority = authority.to_suggester_authority(category);
        let id = header_user_id
            .or_else(|| principal.0.as_ref().map(|c| c.sub.clone()))
            .unwrap_or_else(|| "owner".to_string());
        Ok(ResolvedSuggester {
            display: display_override.map(str::to_string).unwrap_or_else(|| id.clone()),
            id,
            kind: ParticipantKind::Collaborator,
            trust: if suggester_authority.bound_identity {
                ParticipantTrust::Trusted
            } else {
                ParticipantTrust::Untrusted
            },
            grant_id: None,
            approval_policy: None,
            authority: suggester_authority,
            grant_tenant: tenant_ctx.clone(),
        })
    }
}

/// The approver's `(id, display)` for a resolution / auto-approval record. Prefers
/// the resolved principal (org-context M3 Stage 3), falling back to the interim
/// `x-ah-user-id` / `x-ah-approver-name` headers (deleted in Stage 4) and finally
/// the single-user `owner` default so approvals always record an approver.
fn approver_identity(principal: &RequestPrincipal, headers: &HeaderMap) -> (String, String) {
    let id = principal
        .0
        .as_ref()
        .map(|c| c.sub.clone())
        .or_else(|| header_str(headers, HDR_USER_ID).map(str::to_string))
        .unwrap_or_else(|| "owner".to_string());
    let name = principal
        .0
        .as_ref()
        .map(|c| c.sub.clone())
        .or_else(|| header_str(headers, HDR_APPROVER_NAME).map(str::to_string))
        .unwrap_or_else(|| id.clone());
    (id, name)
}

// ── Notification publish (best-effort) ───────────────────────────────────────

/// Publish a `DraftApproval`-kind notification for a pending proposal to the
/// approver(s), when a router seam is wired (`Session-Sharing.md` §"The proposal
/// → approval → deliver pipeline": an inline card + inbox item). Best-effort:
/// with no router configured (OSS default) the proposal is still persisted and
/// listable — the queue does not depend on the alert.
async fn publish_pending_notification(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    rec: &SessionSuggestionRecord,
) {
    let Some(router) = state.suggestion_notifier.clone() else {
        return;
    };
    // Route the approval alert to the org-context escalation chain's role for the
    // proposal's request category, falling back to the historical
    // `session_approver` role. Derived ENTIRELY from the proposal's persisted
    // `category` + the workspace `.ah/org/org.toml` — never from a request header
    // or any client-supplied string (the same fail-closed seam the grantee
    // resolver uses).
    let approver_role = resolve_pending_notification_role(state, tenant_ctx, session_id, rec).await;
    use ah_notification_routing::{
        ContentFormat, NewNotification, NotificationKind, NotificationPayload,
        NotificationRecipient, NotificationSource, Urgency,
    };
    let mut extras = serde_json::Map::new();
    extras.insert(
        "suggestion_id".into(),
        serde_json::Value::String(rec.id.clone()),
    );
    extras.insert(
        "session_id".into(),
        serde_json::Value::String(session_id.to_string()),
    );
    extras.insert(
        "suggester_id".into(),
        serde_json::Value::String(rec.suggester_id.clone()),
    );
    let notif = NewNotification {
        // Route to whoever holds the approver role in the tenant — first
        // reachable wins (the org escalation chain; the role name is the
        // moderated-driving approver scope).
        recipient: NotificationRecipient::Role {
            tenant_id: tenant_ctx.tenant_id().as_str().to_string(),
            role: approver_role,
        },
        kind: NotificationKind::DraftApproval,
        urgency: Urgency::Medium,
        source: NotificationSource::ManagerAgent {
            session_id: session_id.to_string(),
        },
        payload: NotificationPayload {
            title: format!(
                "Suggestion from {} awaiting approval",
                rec.suggester_display
            ),
            body: Some(rec.body.clone()),
            body_format: ContentFormat::Text,
            attachments: Vec::new(),
            extras: serde_json::Value::Object(extras),
        },
        expect_response: true,
        response_schema: None,
        expires_at: None,
        correlation_id: rec.correlated_notification_id.clone(),
        idempotency_key: Some(rec.id.clone()),
    };
    if let Err(err) = router.publish(notif).await {
        tracing::warn!(error = %err, "failed to publish moderated-driving suggestion notification");
    }
}

/// The role the pending-approval notification should target: the FIRST role in
/// the org-context `[escalation]` chain for the proposal's request category,
/// falling back to the historical `session_approver` role when there is no
/// category, no org context, no `[escalation]` config, or the chain is empty.
///
/// The category is read from the persisted proposal (`rec.category`, the typed
/// [`RequestCategory`] the suggestion is scoped to) and the chain from the
/// session workspace's `.ah/org/org.toml` — loaded the same way the grantee
/// resolver does (`load_for_workspace` on the session's workspace root). It
/// consults **no** request header and **no** client-supplied string, so a client
/// cannot redirect the approval alert.
async fn resolve_pending_notification_role(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    rec: &SessionSuggestionRecord,
) -> String {
    const DEFAULT_APPROVER_ROLE: &str = "session_approver";

    // No category, or an unrecognized one ⇒ historical default (unchanged).
    let Some(category) = rec.category.as_deref().and_then(RequestCategory::parse) else {
        return DEFAULT_APPROVER_ROLE.to_string();
    };

    // Resolve the session's workspace root, then load the org context from it —
    // the same fail-closed seam the grantee resolver uses. Any failure to resolve
    // the session, or absent / malformed `.ah/org/`, keeps the historical
    // default so existing deployments are unchanged.
    let Ok(internal) = require_tenant_session(state, tenant_ctx, session_id).await else {
        return DEFAULT_APPROVER_ROLE.to_string();
    };
    let workspace_root = std::path::Path::new(internal.session.workspace.mount_path.as_str());
    let chain = match ah_org_context::load_for_workspace(workspace_root) {
        Ok(Some(org)) => org.escalation_chain(category),
        // No `.ah/org/` (solo), or a malformed document: do not widen or redirect
        // routing — fall back to the historical default.
        Ok(None) | Err(_) => Vec::new(),
    };

    chain.into_iter().next().unwrap_or_else(|| DEFAULT_APPROVER_ROLE.to_string())
}

// ── Delivery on approval ─────────────────────────────────────────────────────

/// Deliver an approved proposal to the agent with nested attribution, emitting
/// the suggester's (first-time) join announcement and recording the framing.
/// Returns the host-generated nested attribution header the agent saw.
async fn deliver_approved(
    state: &AppState,
    grant_tenant: &TenantContext,
    session_id: &str,
    rec: &SessionSuggestionRecord,
    approver_name: &str,
) -> ServerResult<String> {
    let internal = require_tenant_session(state, grant_tenant, session_id).await?;
    let suggester = suggester_participant(rec, /* elevated */ true);

    // Join announcement on first *approved* proposal (Session-Sharing.md
    // §"Roster, presence, and authority": announced only when the first
    // proposal is approved — an un-acted proposal changes nothing to announce).
    let events = load_session_events(state, session_id).await;
    let roster = SessionRoster::from_events(&events);
    let already = roster
        .get(&rec.suggester_id)
        .map(|e| e.state != ParticipantState::Left)
        .unwrap_or(false);
    if !already {
        let ts = now_millis();
        state
            .session_store
            .add_session_event(
                session_id,
                SessionEvent::participant(&suggester, ParticipantTransition::Joined, ts),
            )
            .await?;
        state
            .session_store
            .add_session_event(
                session_id,
                SessionEvent::context_injection(
                    ContextInjectionTag::ParticipantJoined,
                    Some(&rec.suggester_id),
                    render_join_announcement(&suggester),
                    ts,
                ),
            )
            .await?;
    }

    // Nested attribution: [from: X (suggested), approved by Y].
    let body = rec.delivered_body();
    let framed = render_suggestion_delivery(&suggester, approver_name, body);
    let marker = suggestion_framing_marker(&suggester, approver_name);

    // Record the framing marker for auditability (M1 parity).
    state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::context_injection(
                ContextInjectionTag::Attribution,
                Some(&rec.suggester_id),
                marker.clone(),
                now_millis(),
            ),
        )
        .await?;

    // Deliver the fully-framed text verbatim through the unified delivery path
    // (from = None: the nested header is already rendered, so it is not
    // re-framed) — it reaches the agent and is recorded on the durable history.
    deliver_to_session_as(
        state.session_store.clone(),
        state.task_controller.clone(),
        None,
        session_id,
        internal.session.status,
        &framed,
        SessionDeliverer::Human,
        None,
    )
    .await?;

    Ok(marker)
}

// ── Handlers ─────────────────────────────────────────────────────────────────

/// `POST /api/v1/sessions/{id}/suggestions` — submit a proposal.
pub async fn submit_suggestion(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
    Json(req): Json<SubmitSuggestionRequest>,
) -> ServerResult<(StatusCode, Json<SubmitSuggestionResponse>)> {
    let body = req.input.trim().to_string();
    if body.is_empty() {
        return Err(ServerError::BadRequest(
            "suggestion body cannot be empty".to_string(),
        ));
    }

    // The proposal's request category drives which grant the suggester's org role
    // must hold to auto-approve. A generic follow-up prompt (no category) is a
    // steering proposal, so it maps to `task.steer` — the default steering grant.
    let category = req
        .category
        .as_deref()
        .and_then(RequestCategory::parse)
        .unwrap_or(RequestCategory::TaskSteer);

    let suggester = resolve_suggester(
        &state,
        &tenant_ctx,
        &session_id,
        &principal,
        &headers,
        &params,
        category,
        req.display_name.as_deref(),
    )
    .await?;
    require_tenant_session(&state, &suggester.grant_tenant, &session_id).await?;

    // Auto-approval: the answering-policy / autonomy-curve dial. An
    // under-granted / unbound suggester is always held; a role holding the grant
    // auto-approves within the consent boundary.
    let decision = resolve_auto_approval(suggester.approval_policy, suggester.authority);
    let hold_reason = match decision {
        AutoApprovalDecision::AutoApprove => None,
        AutoApprovalDecision::AutoApproveAfterDelay => Some("auto_after_delay".to_string()),
        AutoApprovalDecision::HoldForHuman => Some("await_human".to_string()),
    };

    let id = uuid::Uuid::new_v4().to_string();
    let correlation = uuid::Uuid::new_v4().to_string();
    let created_at = now_secs();
    let store = SessionSuggestionStore::new(state.db.pool());
    let created = store
        .create(&NewSessionSuggestion {
            id: id.clone(),
            session_id: session_id.clone(),
            tenant_id: suggester.grant_tenant.tenant_id().as_str().to_string(),
            grant_id: suggester.grant_id.clone(),
            suggester_id: suggester.id.clone(),
            suggester_kind: suggester.kind.wire_tag().to_string(),
            suggester_display: suggester.display.clone(),
            suggester_trust: match suggester.trust {
                ParticipantTrust::Trusted => "trusted".to_string(),
                ParticipantTrust::Untrusted => "untrusted".to_string(),
            },
            category: req.category.clone(),
            body: body.clone(),
            hold_reason,
            correlated_notification_id: Some(correlation),
            created_at,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("failed to persist suggestion: {e}")))?;

    audit_suggestion(
        &state,
        &suggester.grant_tenant,
        "suggest:submit",
        &session_id,
        &created.id,
        Some(&suggester.id),
        serde_json::json!({
            "originator": suggester.id,
            "suggester_kind": created.suggester_kind,
            "auto_approve": matches!(decision, AutoApprovalDecision::AutoApprove),
        }),
        true,
    )
    .await;

    if matches!(decision, AutoApprovalDecision::AutoApprove) {
        // Deliver immediately: the policy vouches for it. The approver is the
        // policy itself (the org role that holds the grant) — recorded under the
        // resolved principal, falling back to the interim header / policy label.
        let approver_name = principal
            .0
            .as_ref()
            .map(|c| c.sub.clone())
            .or_else(|| header_str(&headers, HDR_APPROVER_NAME).map(str::to_string))
            .unwrap_or_else(|| "auto-approval policy".to_string());
        let approver_name = approver_name.as_str();
        let marker = deliver_approved(
            &state,
            &suggester.grant_tenant,
            &session_id,
            &created,
            approver_name,
        )
        .await?;
        let decided = store
            .resolve(
                &created.id,
                suggester.grant_tenant.tenant_id().as_str(),
                "approved",
                approver_name,
                None,
                None,
                now_secs(),
            )
            .await
            .map_err(|e| ServerError::Internal(format!("failed to record auto-approval: {e}")))?;
        audit_suggestion(
            &state,
            &suggester.grant_tenant,
            "suggest:auto_approve",
            &session_id,
            &decided.id,
            Some(approver_name),
            serde_json::json!({
                "originator": decided.suggester_id,
                "approver": approver_name,
                "auto": true,
            }),
            true,
        )
        .await;
        return Ok((
            StatusCode::CREATED,
            Json(SubmitSuggestionResponse {
                suggestion: record_to_contract(decided),
                auto_approved: true,
                attribution: Some(marker),
            }),
        ));
    }

    // Held: publish the approver's inline card + inbox item (best-effort).
    publish_pending_notification(&state, &suggester.grant_tenant, &session_id, &created).await;

    Ok((
        StatusCode::CREATED,
        Json(SubmitSuggestionResponse {
            suggestion: record_to_contract(created),
            auto_approved: false,
            attribution: None,
        }),
    ))
}

/// `GET /api/v1/sessions/{id}/suggestions` — list proposals (approvers).
pub async fn list_suggestions(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> ServerResult<Json<ListSuggestionsResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    // Default to the pending queue; `?status=all` returns every proposal.
    let status = match params.get("status").map(String::as_str) {
        None | Some("pending") => Some("pending"),
        Some("all") => None,
        Some(other) => Some(other),
    };
    let store = SessionSuggestionStore::new(state.db.pool());
    let rows = store
        .list_for_session(&session_id, tenant_ctx.tenant_id().as_str(), status)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to list suggestions: {e}")))?;
    Ok(Json(ListSuggestionsResponse {
        suggestions: rows.into_iter().map(record_to_contract).collect(),
    }))
}

/// The approver identity recorded for a proposal auto-approved by the
/// delay-expiry reaper (`ApprovalPolicy::AutoAfterDelay`, delay lapsed with no
/// human intervention). The system itself vouches for the delivery. Prefixed
/// with the same "auto-approval policy" phrase the immediate-approve-on-submit
/// path uses, so downstream attribution reads consistently.
pub(crate) const AUTO_AFTER_DELAY_APPROVER: &str = "auto-approval policy (after delay)";

/// The shared **resolve → deliver** core used by the human approve handler, the
/// immediate auto-approve on submit, and the delay-expiry reaper. It records the
/// terminal decision first (pending-guarded, so a concurrent decision loses the
/// race and we never double-deliver) and then delivers the approved proposal
/// through the single [`deliver_approved`] path (nested attribution, join
/// announcement, framing marker, `Session::deliver`). It does NOT write the
/// lifecycle audit event — each caller records its own action label
/// (`suggest:approve` vs. `suggest:auto_approve`). Returns the pre-decision
/// pending record (for audit originator), the decided record, and the
/// host-generated attribution marker.
async fn resolve_and_deliver(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    suggestion_id: &str,
    approver_id: &str,
    approver_name: &str,
    edited_body: Option<&str>,
) -> ServerResult<(SessionSuggestionRecord, SessionSuggestionRecord, String)> {
    let store = SessionSuggestionStore::new(state.db.pool());
    let pending = store
        .get(suggestion_id, tenant_ctx.tenant_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load suggestion: {e}")))?
        .filter(|s| s.session_id == session_id)
        .ok_or_else(|| ServerError::NotFound(format!("suggestion {suggestion_id}")))?;

    // Record the decision first (pending-guarded) so a concurrent approve loses
    // the race and we never double-deliver.
    let decided = store
        .resolve(
            suggestion_id,
            tenant_ctx.tenant_id().as_str(),
            "approved",
            approver_id,
            edited_body,
            None,
            now_secs(),
        )
        .await
        .map_err(|e| ServerError::Conflict(format!("cannot approve suggestion: {e}")))?;

    let marker = deliver_approved(state, tenant_ctx, session_id, &decided, approver_name).await?;
    Ok((pending, decided, marker))
}

/// Resolve one proposal to approved (verbatim or edited) and deliver it.
async fn approve_one(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    suggestion_id: &str,
    approver_id: &str,
    approver_name: &str,
    edited_body: Option<&str>,
) -> ServerResult<(SessionSuggestionRecord, String)> {
    let (pending, decided, marker) = resolve_and_deliver(
        state,
        tenant_ctx,
        session_id,
        suggestion_id,
        approver_id,
        approver_name,
        edited_body,
    )
    .await?;

    audit_suggestion(
        state,
        tenant_ctx,
        "suggest:approve",
        session_id,
        suggestion_id,
        Some(approver_id),
        serde_json::json!({
            "originator": pending.suggester_id,
            "approver": approver_id,
            "editor": edited_body.map(|_| approver_id),
            "edited": edited_body.is_some(),
        }),
        true,
    )
    .await;

    Ok((decided, marker))
}

/// Auto-approve + deliver a single proposal whose `AutoAfterDelay` delay has
/// lapsed with no human decision — the delay-expiry reaper's per-proposal action
/// (WS10 / M9). Reuses the exact [`resolve_and_deliver`] path the human approve
/// handler uses (so there is a single delivery path with identical
/// host-generated nested attribution), then records the auto-approval in the
/// audit trail with the system as approver. The reaper is a background system
/// task with no HTTP caller, so this reads NO request header: the decision rests
/// solely on the persisted `auto_after_delay` policy the operator configured and
/// the elapsed delay. Returns the decided record.
pub(crate) async fn auto_approve_after_delay(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    suggestion_id: &str,
) -> ServerResult<SessionSuggestionRecord> {
    let (pending, decided, _marker) = resolve_and_deliver(
        state,
        tenant_ctx,
        session_id,
        suggestion_id,
        AUTO_AFTER_DELAY_APPROVER,
        AUTO_AFTER_DELAY_APPROVER,
        None,
    )
    .await?;

    audit_suggestion(
        state,
        tenant_ctx,
        "suggest:auto_approve",
        session_id,
        suggestion_id,
        Some(AUTO_AFTER_DELAY_APPROVER),
        serde_json::json!({
            "originator": pending.suggester_id,
            "approver": AUTO_AFTER_DELAY_APPROVER,
            "auto": true,
            "after_delay": true,
        }),
        true,
    )
    .await;

    Ok(decided)
}

/// Resolve one proposal to dismissed after proving that it belongs to the
/// session named by the route.  The ownership check must happen before the
/// pending-state transition: otherwise a batch request containing an id from
/// another session could mutate that other session even though the response
/// reports the item as failed.
async fn dismiss_one(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    suggestion_id: &str,
    approver_id: &str,
    reason: Option<&str>,
) -> ServerResult<SessionSuggestionRecord> {
    let store = SessionSuggestionStore::new(state.db.pool());
    let existing = store
        .get(suggestion_id, tenant_ctx.tenant_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load suggestion: {e}")))?
        .filter(|s| s.session_id == session_id)
        .ok_or_else(|| ServerError::NotFound(format!("suggestion {suggestion_id}")))?;

    let decided = store
        .resolve(
            suggestion_id,
            tenant_ctx.tenant_id().as_str(),
            "dismissed",
            approver_id,
            None,
            reason,
            now_secs(),
        )
        .await
        .map_err(|e| ServerError::Conflict(format!("cannot dismiss suggestion: {e}")))?;

    audit_suggestion(
        state,
        tenant_ctx,
        "suggest:dismiss",
        session_id,
        suggestion_id,
        Some(approver_id),
        serde_json::json!({
            "originator": existing.suggester_id,
            "approver": approver_id,
            "reason": decided.reason,
        }),
        true,
    )
    .await;

    Ok(decided)
}

/// `POST /api/v1/sessions/{id}/suggestions/{sid}/approve` — approve / edit-and-approve.
pub async fn approve_suggestion(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path((session_id, suggestion_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Option<Json<ApproveSuggestionRequest>>,
) -> ServerResult<Json<ResolveSuggestionResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let edited = body
        .and_then(|Json(b)| b.edited_body)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let (approver_id, approver_name) = approver_identity(&principal, &headers);

    let (decided, marker) = approve_one(
        &state,
        &tenant_ctx,
        &session_id,
        &suggestion_id,
        &approver_id,
        &approver_name,
        edited.as_deref(),
    )
    .await?;

    Ok(Json(ResolveSuggestionResponse {
        suggestion: record_to_contract(decided),
        delivered: true,
        attribution: Some(marker),
    }))
}

/// `POST /api/v1/sessions/{id}/suggestions/{sid}/dismiss` — dismiss (never delivered).
pub async fn dismiss_suggestion(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path((session_id, suggestion_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Option<Json<DismissSuggestionRequest>>,
) -> ServerResult<Json<ResolveSuggestionResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let reason = body.and_then(|Json(b)| b.reason);
    let (approver_id, _) = approver_identity(&principal, &headers);

    let decided = dismiss_one(
        &state,
        &tenant_ctx,
        &session_id,
        &suggestion_id,
        &approver_id,
        reason.as_deref(),
    )
    .await?;

    Ok(Json(ResolveSuggestionResponse {
        suggestion: record_to_contract(decided),
        delivered: false,
        attribution: None,
    }))
}

/// `POST /api/v1/sessions/{id}/suggestions/approve-batch` — batch approve.
pub async fn approve_suggestions_batch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BatchResolveRequest>,
) -> ServerResult<Json<BatchResolveResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let (approver_id, approver_name) = approver_identity(&principal, &headers);

    let mut resolved = Vec::new();
    let mut failed = Vec::new();
    for id in &req.ids {
        match approve_one(
            &state,
            &tenant_ctx,
            &session_id,
            id,
            &approver_id,
            &approver_name,
            None,
        )
        .await
        {
            Ok((rec, _)) => resolved.push(record_to_contract(rec)),
            Err(e) => failed.push(BatchFailure {
                id: id.clone(),
                reason: e.to_string(),
            }),
        }
    }
    Ok(Json(BatchResolveResponse { resolved, failed }))
}

/// `POST /api/v1/sessions/{id}/suggestions/dismiss-batch` — batch dismiss.
pub async fn dismiss_suggestions_batch(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<BatchResolveRequest>,
) -> ServerResult<Json<BatchResolveResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let (approver_id, _) = approver_identity(&principal, &headers);
    let mut resolved = Vec::new();
    let mut failed = Vec::new();
    for id in &req.ids {
        match dismiss_one(
            &state,
            &tenant_ctx,
            &session_id,
            id,
            &approver_id,
            req.reason.as_deref(),
        )
        .await
        {
            Ok(rec) => resolved.push(record_to_contract(rec)),
            Err(e) => failed.push(BatchFailure {
                id: id.clone(),
                reason: e.to_string(),
            }),
        }
    }
    Ok(Json(BatchResolveResponse { resolved, failed }))
}

// ── M3 cross-agent inbound → advisor queue ───────────────────────────────────

/// Request body for `POST /api/v1/sessions/{id}/messages` — the M3 cross-agent
/// inbound seam. A peer/advisor agent's `ah agent command message` targeting
/// this session.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundAgentMessageRequest {
    /// The sending agent's id.
    pub from: String,
    /// The sending agent's display name (for attribution).
    #[serde(default)]
    pub display_name: Option<String>,
    /// The message body.
    pub message: String,
    /// `--advisory`: force the recipient-side approval gate (advisor edge).
    #[serde(default)]
    pub advisory: bool,
    /// The org-context request category, if named.
    #[serde(default)]
    pub category: Option<String>,
}

/// Outcome of routing an inbound agent message.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundAgentMessageResponse {
    /// `held` when routed into the approval queue (advisor edge), `delivered`
    /// when delivered directly, `rejected` when a runaway guard tripped.
    pub outcome: String,
    /// The queued proposal id, when held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion_id: Option<String>,
}

/// `POST /api/v1/sessions/{id}/messages` — the single mounted handler for this
/// path, dispatching on the **request body shape**:
///
/// * A [`CrossAgentRequest`](ah_rest_api_contract::cross_agent_messaging::CrossAgentRequest)
///   (the CLI `HttpMessageDispatcher`'s outbound `ah agent command message`,
///   carrying `from_session` + a `recipient` descriptor object) → the M3
///   server-side cross-agent handler ([`crate::cross_agent_human::handle_cross_agent_request`]),
///   which snapshots the live directory, runs policy against the resolved
///   principal's grants, and dispatches on the resolved path (peer-agent deliver
///   / human Notification-Routing await).
/// * An [`InboundAgentMessageRequest`] (M9's inbound peer/advisor edge, camelCase
///   `from` + `message`) → the existing [`post_agent_message`] behavior,
///   **byte-for-byte unchanged**.
///
/// The two shapes are disjoint (`recipient` + `from_session` is present only on
/// the M3 body), so the discriminator is unambiguous. Both branches forward the
/// same authenticated [`RequestPrincipal`]; neither reads an authorization header.
pub async fn post_session_message(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(raw): Json<serde_json::Value>,
) -> ServerResult<axum::response::Response> {
    use axum::response::IntoResponse;

    let is_cross_agent = raw.get("recipient").is_some() && raw.get("from_session").is_some();
    if is_cross_agent {
        let request: ah_rest_api_contract::cross_agent_messaging::CrossAgentRequest =
            serde_json::from_value(raw).map_err(|e| {
                ServerError::BadRequest(format!("invalid CrossAgentRequest body: {e}"))
            })?;
        let (status, json) = crate::cross_agent_human::handle_cross_agent_request(
            &state,
            &tenant_ctx,
            principal.0.as_ref(),
            &session_id,
            &headers,
            request,
        )
        .await?;
        Ok((status, json).into_response())
    } else {
        let request: InboundAgentMessageRequest = serde_json::from_value(raw)
            .map_err(|e| ServerError::BadRequest(format!("invalid agent message body: {e}")))?;
        let (status, json) = post_agent_message(
            axum::Extension(tenant_ctx),
            axum::Extension(principal),
            State(state),
            Path(session_id),
            Json(request),
        )
        .await?;
        Ok((status, json).into_response())
    }
}

/// `POST /api/v1/sessions/{id}/messages` (M9 shape) — route an inbound
/// peer/advisor agent message. An **advisor** edge (`advisory` / under-granted
/// category) is a `HoldForApproval` policy outcome (M3) and routes into the
/// moderated-driving approval queue **instead of** reaching the agent directly; a
/// granted, non-advisory peer message delivers directly as `[from: <peer> (agent)]`.
pub async fn post_agent_message(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(req): Json<InboundAgentMessageRequest>,
) -> ServerResult<(StatusCode, Json<InboundAgentMessageResponse>)> {
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let body = req.message.trim().to_string();
    if body.is_empty() {
        return Err(ServerError::BadRequest(
            "message cannot be empty".to_string(),
        ));
    }
    let display = req.display_name.clone().unwrap_or_else(|| req.from.clone());

    // The request categories the sending session may invoke are the resolved
    // principal's grant set (via `state.grantee_resolver`), NOT any request
    // header. An under-granted category ⇒ the policy engine returns
    // `HoldForApproval`, routing the message into the queue.
    let project = principal.0.as_ref().and_then(|c| c.project_id.as_deref());
    let workspace_root = std::path::Path::new(internal.session.workspace.mount_path.as_str());
    let (_, authority) = state
        .grantee_resolver
        .resolve(
            principal.0.as_ref(),
            &tenant_ctx,
            project,
            Some(workspace_root),
        )
        .await;
    let granted: Vec<String> = authority.grants.iter().map(|c| c.as_str().to_string()).collect();

    let policy = evaluate_message_policy(&MessagePolicyInput {
        category: req.category.clone(),
        granted_categories: granted,
        recipient_class: RecipientClass::TaskPeer,
        advisory: req.advisory,
        budget_remaining: 100,
        depth: 0,
        max_depth: 16,
        fanout: 0,
        max_fanout: 16,
        cross_trust_boundary: false,
    });

    match policy {
        PolicyDecision::HoldForApproval { .. } => {
            // Advisor edge: enqueue as a proposal — it does NOT reach the agent.
            let id = uuid::Uuid::new_v4().to_string();
            let correlation = uuid::Uuid::new_v4().to_string();
            let store = SessionSuggestionStore::new(state.db.pool());
            let created = store
                .create(&NewSessionSuggestion {
                    id: id.clone(),
                    session_id: session_id.clone(),
                    tenant_id: tenant_ctx.tenant_id().as_str().to_string(),
                    grant_id: None,
                    suggester_id: req.from.clone(),
                    suggester_kind: ParticipantKind::PeerAgent.wire_tag().to_string(),
                    suggester_display: display,
                    suggester_trust: "untrusted".to_string(),
                    category: req.category.clone(),
                    body,
                    hold_reason: Some("advisory".to_string()),
                    correlated_notification_id: Some(correlation),
                    created_at: now_secs(),
                })
                .await
                .map_err(|e| {
                    ServerError::Internal(format!("failed to enqueue advisor message: {e}"))
                })?;
            audit_suggestion(
                &state,
                &tenant_ctx,
                "suggest:submit",
                &session_id,
                &created.id,
                Some(&req.from),
                serde_json::json!({ "originator": req.from, "advisor": true }),
                true,
            )
            .await;
            publish_pending_notification(&state, &tenant_ctx, &session_id, &created).await;
            Ok((
                StatusCode::ACCEPTED,
                Json(InboundAgentMessageResponse {
                    outcome: "held".to_string(),
                    suggestion_id: Some(created.id),
                }),
            ))
        }
        PolicyDecision::Deliver { trust } => {
            let participant = Participant {
                participant_id: req.from.clone(),
                kind: ParticipantKind::PeerAgent,
                display_name: display,
                ah_user_id: None,
                trust,
                origin: ParticipantOrigin::default(),
            };
            deliver_to_session_as(
                state.session_store.clone(),
                state.task_controller.clone(),
                None,
                &session_id,
                internal.session.status,
                &body,
                SessionDeliverer::System,
                Some(participant),
            )
            .await?;
            Ok((
                StatusCode::OK,
                Json(InboundAgentMessageResponse {
                    outcome: "delivered".to_string(),
                    suggestion_id: None,
                }),
            ))
        }
        PolicyDecision::Reject { reason } => Err(ServerError::Forbidden(format!(
            "cross-agent message rejected: {reason:?}"
        ))),
    }
}
