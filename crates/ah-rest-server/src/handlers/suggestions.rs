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
//!   auto-approve (the answering-policy / autonomy-curve dial), the proposal's
//!   durable delivery operation is started immediately. During provisioning or
//!   an already-running resume it remains honestly pending until the
//!   materializer acknowledges and finalizes that operation.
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
//! derived from the resolved principal (+ the merged `[org]` configuration)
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
    ResolvedShareGrant, SessionDeliveryAuditEvent, SessionDeliveryCompletion, SessionDeliveryState,
    SessionSuggestionRecord, SessionSuggestionStore, ShareGrantStore, TenantContext, TenantId,
};
use ah_notification_routing::model::Trust;
use ah_notification_routing::{AwaitOutcome, ResolvedNotification};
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
use crate::handlers::sessions::{
    load_session_events, require_tenant_session, require_tenant_session_row,
};
use crate::middleware::tenant::RequestPrincipal;
use crate::session_delivery::{
    PreframedSuggestionRequest, deliver_preframed_suggestion, deliver_to_session_as,
};
use crate::state::AppState;

// ── Attribution headers (authorization is resolved server-side) ──────────────
//
// Authority is derived from the resolved principal + the merged `[org]` configuration via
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

fn tenant_ctx_for(org_id: &str) -> TenantContext {
    match TenantId::new(org_id.to_string()) {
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
        delivery_operation_id: rec.delivery_operation_id,
        delivery_operation_state: rec.delivery_operation_state,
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

fn suggestion_audit_origin(state: &AppState) -> serde_json::Value {
    ah_rest_api_contract::sharing::resolve_origins(
        state.config.public_base_url.as_deref(),
        state.config.sharing.share_base_url.as_deref(),
        state.server_port.unwrap_or_else(|| state.config.bind_addr.port()),
    )
    .ok()
    .map(|origins| serde_json::Value::String(origins.share_origin().as_str().to_string()))
    .unwrap_or(serde_json::Value::Null)
}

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
        obj.entry("origin").or_insert_with(|| suggestion_audit_origin(state));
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
) -> ServerResult<ResolvedShareGrant> {
    use ah_rest_api_contract::sharing::{TokenClaims, authorize_token};
    // Resolution is keyed by the `(session_id, token)` pair and returns only a
    // live grant (hosted: the SECURITY DEFINER resolver), exactly like the M6
    // permalink resolver in `sharing.rs`.
    let store = ShareGrantStore::new(state.db.as_ref());
    let rec = store
        .resolve_for_session(session_id, token)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to resolve share token: {e}")))?
        .ok_or_else(|| ServerError::Forbidden("invalid share token".to_string()))?;
    let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);
    let claims = TokenClaims {
        session_id: &rec.session_id,
        mode: granted_mode,
        scope: parse_scope(&rec.scope),
        expires_at: rec.expires_at,
        revoked_at: None,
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
    // from the resolved principal (+ the merged `[org]` configuration) through the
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
        let grant_tenant = tenant_ctx_for(&rec.org_id);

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

// ── Approver routing (A2: escalation-chain resolution) ───────────────────────

/// The fixed approver role used when no org escalation chain resolves — the
/// solo / OSS default that preserves pre-A2 (Session-Sharing M9) behavior.
const FALLBACK_APPROVER_ROLE: &str = "session_approver";

/// Resolve the approver route for a held proposal from the workspace's org
/// `[escalation]` chain (`Organizational-Context.md` §"[escalation]", A2).
///
/// Returns `(primary_role, chain)` where `primary_role` is the first role in the
/// proposal category's escalation chain and `chain` is the full ordered list of
/// roles to ask (first reachable wins). When there are no `[org]` sections (solo), no
/// `[escalation]` block, or the category resolves to an empty chain, returns the
/// fixed [`FALLBACK_APPROVER_ROLE`] with an empty chain — so solo behavior is
/// unchanged. Best-effort and fail-open: any load/resolve error also falls back.
async fn resolve_approver_route(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    rec: &SessionSuggestionRecord,
) -> (String, Vec<String>) {
    let fallback = (FALLBACK_APPROVER_ROLE.to_string(), Vec::new());
    let Ok(internal) = require_tenant_session(state, tenant_ctx, session_id).await else {
        return fallback;
    };
    let root = std::path::Path::new(internal.session.workspace.mount_path.as_str());
    // CFG4: the escalation chain comes from the merged **org configuration**
    // (org/team fragment + in-tree `[org]` sections), not a standalone org file.
    let Ok(Some(ctx)) = crate::config::resolve_session_org_context(
        &state.db,
        tenant_ctx.org_id().as_str(),
        Some(root),
    )
    .await
    else {
        // No `[org]` sections (solo) or a malformed configuration: fail open to
        // the fixed approver role.
        return fallback;
    };
    // A generic follow-up (no named category) is a steering proposal ⇒ the
    // `task.steer` default, matching `submit_suggestion`'s category derivation.
    let category = rec
        .category
        .as_deref()
        .and_then(RequestCategory::parse)
        .unwrap_or(RequestCategory::TaskSteer);
    let chain: Vec<String> =
        ctx.escalation_chain(category).into_iter().map(str::to_string).collect();
    match chain.first() {
        Some(primary) => (primary.clone(), chain),
        None => fallback,
    }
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

    // A2: resolve the approver route from the org's `[escalation]` chain for the
    // proposal's request category (category-specific → `default` → none), so the
    // notification goes to whoever the org actually designates as the approver —
    // not a fixed role. Solo / no-org-context (and an org with no `[escalation]`
    // block) falls back to the pre-A2 fixed `session_approver` role, so
    // single-user behavior is unchanged.
    let (approver_role, escalation_chain) =
        resolve_approver_route(state, tenant_ctx, session_id, rec).await;
    // Carry the FULL ordered chain so downstream notification dispatch (A9) can
    // widen from the primary approver to the fallbacks — the primary role drives
    // the recipient; the remaining hops are preserved, not lost.
    if !escalation_chain.is_empty() {
        extras.insert(
            "escalation_chain".into(),
            serde_json::Value::Array(
                escalation_chain.iter().map(|r| serde_json::Value::String(r.clone())).collect(),
            ),
        );
    }

    let notif = NewNotification {
        // Route to the primary approver in the org escalation chain (first
        // reachable wins); the remaining chain rides along in `extras` for A9's
        // dispatch to widen through. Absent an org escalation chain the fixed
        // `session_approver` scope is used (solo / OSS default).
        recipient: NotificationRecipient::Role {
            org_id: tenant_ctx.org_id().as_str().to_string(),
            role: approver_role,
        },
        kind: NotificationKind::DraftApproval,
        urgency: Urgency::Medium,
        source: NotificationSource::ManagerAgent {
            session_id: session_id.to_string(),
        },
        trust: Trust::External,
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

// ── DB-backed notification dispatch/await (A9) ───────────────────────────────

/// How long [`post_agent_message`] parks an `--await` held cross-agent message on
/// the approver's decision before falling back to the queued (`held`) outcome.
/// Mirrors the notification router's `DEFAULT_AWAIT_TIMEOUT` (five minutes).
const HELD_MESSAGE_AWAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Park a requester on the held proposal `suggestion_id` until an approver
/// resolves it (Session-Sharing M3 item A9). Registers a oneshot on the shared
/// [`PendingAwaitRegistry`](ah_notification_routing::PendingAwaitRegistry)
/// (`state.notification_awaiters` — the same in-process response channel
/// [`NotificationRouter::publish_and_await`](ah_notification_routing::NotificationRouter::publish_and_await)
/// drives) keyed by the proposal id. The durable source is also polled so a
/// background recovery worker which finalizes after the HTTP approval handler
/// has returned still releases this requester. The poll answers an approval
/// only while the waiter is still registered: an approval finalizing in this
/// process takes the waiter first ([`HeldRequesterWaiter`]) and answers through
/// it, so the requester always hears that approval in its own words (the
/// approver's display name), never the durable row's approver id that the poll
/// would render when it lands between that approval's commit and its wake-up.
/// Both paths are bounded by
/// [`HELD_MESSAGE_AWAIT_TIMEOUT`]. Returns the decision text on resolution, or
/// `None` on timeout / cancellation (the caller then returns the queued `held`
/// outcome so the requester is never wedged).
async fn park_held_message_for_reply(
    state: &AppState,
    tenant_ctx: &TenantContext,
    suggestion_id: &str,
) -> Option<String> {
    let id = uuid::Uuid::parse_str(suggestion_id).ok()?;
    let mut rx = state.notification_awaiters.insert(id);
    let mut deadline = Box::pin(tokio::time::sleep(HELD_MESSAGE_AWAIT_TIMEOUT));
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(250));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let store =
        SessionSuggestionStore::for_database(state.db.as_ref(), tenant_ctx.org_id().as_str());
    loop {
        tokio::select! {
            resolved = &mut rx => {
                use ah_notification_routing::ResponsePayload;
                return match resolved {
                    Ok(AwaitOutcome::Resolved(boxed)) => Some(match boxed.response {
                        ResponsePayload::Text { value } => value,
                        ResponsePayload::Acknowledge => "approved".to_string(),
                        other => format!("{other:?}"),
                    }),
                    _ => {
                        let _ = state.notification_awaiters.take(id);
                        None
                    }
                };
            }
            _ = poll.tick() => {
                match store.get(suggestion_id, tenant_ctx.org_id().as_str()).await {
                    Ok(Some(record))
                        if record.status == SuggestionStatus::Approved.as_str()
                            && state.notification_awaiters.has_awaiter(id) =>
                    {
                        let _ = state.notification_awaiters.take(id);
                        let approver = record.decided_by.as_deref().unwrap_or("approver");
                        return Some(format!(
                            "approved by {approver}{}",
                            if record.edited_body.is_some() { " (edited)" } else { "" }
                        ));
                    }
                    Ok(Some(record)) if record.status == SuggestionStatus::Dismissed.as_str() => {
                        let _ = state.notification_awaiters.take(id);
                        return Some(match record.reason {
                            Some(reason) => format!("dismissed: {reason}"),
                            None => "dismissed".to_string(),
                        });
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let _ = state.notification_awaiters.take(id);
                        return None;
                    }
                    Err(error) => {
                        tracing::warn!(
                            suggestion_id,
                            %error,
                            "failed to poll durable held-message decision"
                        );
                    }
                }
            }
            _ = &mut deadline => {
                let _ = state.notification_awaiters.take(id);
                return None;
            }
        }
    }
}

/// Resume a requester parked on a held cross-agent message (A9): when the held
/// proposal `rec` is resolved (approved / dismissed), wake the
/// `publish_and_await`-style awaiter registered on `state.notification_awaiters`
/// so the parked [`post_agent_message`] call returns the decision. Best-effort +
/// idempotent: a no-op when no requester parked on this proposal (the common
/// non-`--await` path) — `has_awaiter` short-circuits and the queue is
/// unaffected. The synthetic [`ResolvedNotification`] carries the real decision
/// `outcome` (the payload the requester reads); its notification envelope mirrors
/// the dispatched `DraftApproval` so the correlation id / proposal id line up.
fn resume_awaiting_requester(
    state: &AppState,
    tenant_ctx: &TenantContext,
    rec: &SessionSuggestionRecord,
    outcome: ah_notification_routing::ResponsePayload,
) {
    let Ok(id) = uuid::Uuid::parse_str(&rec.id) else {
        return;
    };
    if !state.notification_awaiters.has_awaiter(id) {
        return;
    }
    let _ = state
        .notification_awaiters
        .resolve(id, held_message_decision(tenant_ctx, rec, outcome));
}

/// The synthetic [`ResolvedNotification`] a parked requester receives for the
/// decision `outcome` on the held proposal `rec` (see
/// [`resume_awaiting_requester`]).
fn held_message_decision(
    tenant_ctx: &TenantContext,
    rec: &SessionSuggestionRecord,
    outcome: ah_notification_routing::ResponsePayload,
) -> ResolvedNotification {
    use ah_notification_routing::{
        ContentFormat, Notification, NotificationKind, NotificationPayload, NotificationRecipient,
        NotificationSource, NotificationState, Urgency,
    };
    let id = uuid::Uuid::parse_str(&rec.id).unwrap_or_default();
    let now = chrono::Utc::now();
    let tenant = tenant_ctx.org_id().as_str().to_string();
    ResolvedNotification {
        notification: Notification {
            id,
            org_id: tenant.clone(),
            recipient: NotificationRecipient::Role {
                org_id: tenant,
                role: FALLBACK_APPROVER_ROLE.to_string(),
            },
            kind: NotificationKind::DraftApproval,
            urgency: Urgency::Medium,
            source: NotificationSource::ManagerAgent {
                session_id: rec.session_id.clone(),
            },
            trust: Trust::External,
            payload: NotificationPayload {
                title: format!("Decision on proposal from {}", rec.suggester_display),
                body: rec.edited_body.clone().or_else(|| Some(rec.body.clone())),
                body_format: ContentFormat::Text,
                attachments: Vec::new(),
                extras: serde_json::Value::Null,
            },
            expect_response: true,
            response_schema: None,
            state: NotificationState::Completed,
            created_at: now,
            expires_at: None,
            completed_at: Some(now),
            correlation_id: rec.correlated_notification_id.clone(),
            idempotency_key: Some(rec.id.clone()),
        },
        response: outcome,
        responded_via_sink: "suggestion_approval".to_string(),
        responded_at: now,
    }
}

/// The waiter of a requester parked on a held proposal (A9), taken out of
/// `state.notification_awaiters` by an approval while it finalizes.
///
/// Taking it before the approval commits means that, until this approval
/// answers, nothing else does: in particular not the parked requester's own
/// durable poll ([`park_held_message_for_reply`]), which would otherwise answer
/// as soon as it saw the committed row, with the approver's id instead of the
/// name this approval renders. If the approval ends without answering (it
/// failed, or only queued a delivery that a later finalization completes),
/// dropping the guard puts the waiter back, and that later decision still
/// reaches the requester.
struct HeldRequesterWaiter<'a> {
    registry: &'a ah_notification_routing::PendingAwaitRegistry,
    waiter: Option<(uuid::Uuid, tokio::sync::oneshot::Sender<AwaitOutcome>)>,
}

impl<'a> HeldRequesterWaiter<'a> {
    /// Take the waiter parked on `suggestion_id`, if any.
    fn take(
        registry: &'a ah_notification_routing::PendingAwaitRegistry,
        suggestion_id: &str,
    ) -> Self {
        let waiter = uuid::Uuid::parse_str(suggestion_id)
            .ok()
            .and_then(|id| registry.take(id).map(|sender| (id, sender)));
        Self { registry, waiter }
    }

    /// Answer the parked requester with `decision`.
    fn answer(mut self, decision: ResolvedNotification) {
        if let Some((_, sender)) = self.waiter.take() {
            let _ = sender.send(AwaitOutcome::Resolved(Box::new(decision)));
        }
    }
}

impl Drop for HeldRequesterWaiter<'_> {
    fn drop(&mut self) {
        if let Some((id, sender)) = self.waiter.take() {
            self.registry.restore(id, sender);
        }
    }
}

// ── Delivery on approval ─────────────────────────────────────────────────────

fn durable_approval_audits(
    state: &AppState,
    rec: &SessionSuggestionRecord,
    approver_id: &str,
    auto_after_delay: Option<bool>,
) -> Vec<SessionDeliveryAuditEvent> {
    let origin = suggestion_audit_origin(state);
    let mut events = vec![SessionDeliveryAuditEvent {
        action: "suggest:approve".to_string(),
        details: serde_json::json!({
            "originator": rec.suggester_id,
            "approver": approver_id,
            "editor": rec.edited_body.as_ref().map(|_| approver_id),
            "edited": rec.edited_body.is_some(),
            "actor": approver_id,
            "origin": origin,
        }),
    }];
    if let Some(after_delay) = auto_after_delay {
        let mut details = serde_json::json!({
            "originator": rec.suggester_id,
            "approver": approver_id,
            "auto": true,
            "actor": approver_id,
            "origin": suggestion_audit_origin(state),
        });
        if after_delay {
            details["after_delay"] = serde_json::Value::Bool(true);
        }
        events.push(SessionDeliveryAuditEvent {
            action: "suggest:auto_approve".to_string(),
            details,
        });
    }
    events
}

/// Deliver an approved proposal to the agent with nested attribution, emitting
/// the suggester's (first-time) join announcement and recording the framing.
/// Returns the host-generated nested attribution header the agent saw.
async fn deliver_approved(
    state: &AppState,
    grant_tenant: &TenantContext,
    session_id: &str,
    rec: &SessionSuggestionRecord,
    approver_id: &str,
    approver_name: &str,
    audit_events: Vec<SessionDeliveryAuditEvent>,
) -> ServerResult<(String, bool)> {
    let internal = require_tenant_session(state, grant_tenant, session_id).await?;
    let suggester = suggester_participant(rec, /* elevated */ true);

    // Join announcement on first *approved* proposal (Session-Sharing.md
    // §"Roster, presence, and authority": announced only when the first
    // proposal is approved — an un-acted proposal changes nothing to announce).
    let events = load_session_events(state, session_id, "suggestion_delivery").await;
    let roster = SessionRoster::from_events(&events);
    let already = roster
        .get(&rec.suggester_id)
        .map(|e| e.state != ParticipantState::Left)
        .unwrap_or(false);
    // Nested attribution: [from: X (suggested), approved by Y].
    let body = rec.delivered_body();
    let framed = render_suggestion_delivery(&suggester, approver_name, body);
    let marker = suggestion_framing_marker(&suggester, approver_name);

    // Stage roster and attribution history until the delivery transport has
    // acknowledged the complete structured frame. This preserves the expected
    // event order without leaking a join, activation, or framing marker for a
    // prompt the agent could not consume.
    let ts = now_millis();
    let transition = if already {
        ParticipantTransition::Active
    } else {
        ParticipantTransition::Joined
    };
    let mut context_events = vec![SessionEvent::participant(&suggester, transition, ts)];
    if !already {
        context_events.push(SessionEvent::context_injection(
            ContextInjectionTag::ParticipantJoined,
            Some(&rec.suggester_id),
            render_join_announcement(&suggester),
            ts,
        ));
    }
    context_events.push(SessionEvent::context_injection(
        ContextInjectionTag::Attribution,
        Some(&rec.suggester_id),
        marker.clone(),
        ts,
    ));

    // Deliver the fully-framed text verbatim through the unified delivery path
    // (from = None: the nested header is already rendered, so it is not
    // re-framed) — it reaches the agent and is recorded on the durable history.
    let (_outcome, newly_finalized) = deliver_preframed_suggestion(
        state.session_store.clone(),
        state.task_controller.clone(),
        PreframedSuggestionRequest {
            session_id,
            liveness_status: internal.session.status,
            message: &framed,
            context_events,
            suggestion_id: rec.id.clone(),
            decided_by: approver_id.to_string(),
            edited_body: rec.edited_body.clone(),
            decided_at: now_secs(),
            audit_events,
        },
    )
    .await?;

    Ok((marker, newly_finalized))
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
    require_tenant_session_row(&state, &suggester.grant_tenant, &session_id).await?;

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
    let store = SessionSuggestionStore::for_database(
        state.db.as_ref(),
        suggester.grant_tenant.org_id().as_str(),
    );
    let created = store
        .create(&NewSessionSuggestion {
            id: id.clone(),
            session_id: session_id.clone(),
            org_id: suggester.grant_tenant.org_id().as_str().to_string(),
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
        // Use the same claim -> acknowledged delivery -> finalize sequence as
        // human and delayed-policy approvals. Leaving this immediate path
        // outside the claim would let a concurrent approver deliver the same
        // newly-created suggestion a second time before `resolve` ran.
        let (decided, marker) = approve_one(
            &state,
            &suggester.grant_tenant,
            ApprovalResolution {
                session_id: &session_id,
                suggestion_id: &created.id,
                approver_id: approver_name,
                approver_name,
                edited_body: None,
                auto_after_delay: Some(false),
            },
        )
        .await?;
        let delivered = decided.status == SuggestionStatus::Approved.as_str();
        return Ok((
            StatusCode::CREATED,
            Json(SubmitSuggestionResponse {
                suggestion: record_to_contract(decided),
                auto_approved: true,
                attribution: delivered.then_some(marker),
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
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    // Default to the pending queue; `?status=all` returns every proposal.
    let status = match params.get("status").map(String::as_str) {
        None | Some("pending") => Some("pending"),
        Some("all") => None,
        Some(other) => Some(other),
    };
    let store =
        SessionSuggestionStore::for_database(state.db.as_ref(), tenant_ctx.org_id().as_str());
    let rows = store
        .list_for_session(&session_id, tenant_ctx.org_id().as_str(), status)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to list suggestions: {e}")))?;
    Ok(Json(ListSuggestionsResponse {
        suggestions: rows.into_iter().map(record_to_contract).collect(),
    }))
}

/// Resolve one proposal to approved (verbatim or edited) and deliver it.
struct ApprovalResolution<'a> {
    session_id: &'a str,
    suggestion_id: &'a str,
    approver_id: &'a str,
    approver_name: &'a str,
    edited_body: Option<&'a str>,
    auto_after_delay: Option<bool>,
}

async fn approve_one(
    state: &AppState,
    tenant_ctx: &TenantContext,
    resolution: ApprovalResolution<'_>,
) -> ServerResult<(SessionSuggestionRecord, String)> {
    let ApprovalResolution {
        session_id,
        suggestion_id,
        approver_id,
        approver_name,
        edited_body,
        auto_after_delay,
    } = resolution;
    let store =
        SessionSuggestionStore::for_database(state.db.as_ref(), tenant_ctx.org_id().as_str());
    let pending = store
        .get(suggestion_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load suggestion: {e}")))?
        .filter(|s| s.session_id == session_id)
        .ok_or_else(|| ServerError::NotFound(format!("suggestion {suggestion_id}")))?;
    let was_pending = pending.status == SuggestionStatus::Pending.as_str();
    // A9: hold a parked requester's waiter until this approval answers it (or
    // puts it back), so the requester's durable poll cannot answer first.
    let held_requester = if was_pending {
        Some(HeldRequesterWaiter::take(
            &state.notification_awaiters,
            suggestion_id,
        ))
    } else {
        None
    };

    // The suggestion stays honestly pending while its durable operation moves
    // through claimed/in-flight/acknowledged. The source row is reserved by the
    // operation id and becomes approved atomically with delivered history.
    let mut approval = pending.clone();
    approval.edited_body = edited_body.map(str::to_string);
    let approval_audits = durable_approval_audits(state, &approval, approver_id, auto_after_delay);
    let delivery = deliver_approved(
        state,
        tenant_ctx,
        session_id,
        &approval,
        approver_id,
        approver_name,
        approval_audits.clone(),
    )
    .await;
    let (marker, _newly_finalized) = match delivery {
        Ok((marker, newly_finalized)) => (marker, newly_finalized),
        Err(error) => {
            let suggester = suggester_participant(&approval, /* elevated */ true);
            let expected_message =
                render_suggestion_delivery(&suggester, approver_name, approval.delivered_body());
            let expected_completion = SessionDeliveryCompletion::Suggestion {
                suggestion_id: suggestion_id.to_string(),
                decided_by: approver_id.to_string(),
                edited_body: edited_body.map(str::to_string),
                // Retry compatibility intentionally ignores the first
                // reservation's wall-clock decision timestamp.
                decided_at: 0,
                audit_events: approval_audits,
            };
            let operation = state
                .session_store
                .session_delivery_store(tenant_ctx.org_id().as_str())
                .ok_or_else(|| {
                    ServerError::NotImplemented(
                        "session suggestion delivery requires the durable inbox".to_string(),
                    )
                })?
                .get_for_source(tenant_ctx.org_id().as_str(), "suggestion", suggestion_id)
                .await
                .map_err(|store_error| ServerError::Internal(store_error.to_string()))?;
            let exact_in_progress = operation.as_ref().is_some_and(|operation| {
                operation.session_id == session_id
                    && operation.message == expected_message
                    && operation.completion.retry_compatible(&expected_completion)
                    && matches!(
                        operation.state,
                        SessionDeliveryState::Claimed
                            | SessionDeliveryState::InFlight
                            | SessionDeliveryState::Acknowledged
                            | SessionDeliveryState::Delivered
                    )
            });
            if !exact_in_progress {
                return Err(error);
            }
            (suggestion_framing_marker(&suggester, approver_name), false)
        }
    };
    let decided = store
        .get(suggestion_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load finalized suggestion: {e}")))?
        .ok_or_else(|| ServerError::Internal("finalized suggestion disappeared".into()))?;

    // Wake a parked requester only after transport acknowledgement, delivered
    // history, and source finalization committed atomically. A queued
    // provisioning/resume operation is not an approval outcome yet: the guard
    // is then dropped, which puts the waiter back for the later finalization.
    if let Some(held_requester) = held_requester {
        if decided.status == SuggestionStatus::Approved.as_str() {
            held_requester.answer(held_message_decision(
                tenant_ctx,
                &decided,
                ah_notification_routing::ResponsePayload::Text {
                    value: format!(
                        "approved by {approver_name}{}",
                        if edited_body.is_some() {
                            " (edited)"
                        } else {
                            ""
                        }
                    ),
                },
            ));
        }
    }

    Ok((decided, marker))
}

// ── Auto-approval-after-delay reaper (M9, item A11) ──────────────────────────
//
// A `suggest` grant whose [`ApprovalPolicy`] is `AutoAfterDelay` holds each
// proposal for a human *for a bounded delay only*: if no approver acts within
// that window, the policy vouches for the proposal and it auto-approves.
// [`resolve_auto_approval`] records that decision at submit time by holding the
// proposal with `hold_reason = "auto_after_delay"` (see [`submit_suggestion`]);
// this background sweep is what finally approves it once the delay lapses. It
// goes through the SAME [`approve_one`] path a human approve / batch-approve
// uses -- so the delivery, nested attribution, audit, and exclusive claim
// idempotency are all shared — attributed to the auto-approval **policy**, never
// a spoofed human.

/// Default delay after which an `AutoAfterDelay` proposal auto-approves if no
/// human has acted. `ApprovalPolicy::AutoAfterDelay` carries no per-grant delay
/// in the contract, so the server applies this single default window.
pub const AUTO_APPROVAL_DELAY: std::time::Duration = std::time::Duration::from_secs(300);

/// How often the background reaper sweeps for due `auto_after_delay` proposals.
pub const AUTO_APPROVAL_SWEEP_TICK: std::time::Duration = std::time::Duration::from_secs(10);

/// The approver identity recorded (and rendered in `approved by …`) when the
/// delay elapses and the policy — not a human — approves the proposal. Matches
/// the immediate-auto-approval fallback label in [`submit_suggestion`].
pub const AUTO_APPROVAL_APPROVER: &str = "auto-approval policy";

/// Spawn the background auto-approval reaper. It ticks every
/// [`AUTO_APPROVAL_SWEEP_TICK`] and auto-approves every pending
/// `auto_after_delay` proposal whose [`AUTO_APPROVAL_DELAY`] has elapsed. The
/// task lives for the lifetime of the process (`tokio::spawn` detaches it);
/// tests drive a single deterministic tick via [`run_auto_approval_sweep_at`].
pub fn spawn_auto_approval_reaper(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(AUTO_APPROVAL_SWEEP_TICK);
        // Skip the immediate first tick (interval fires at once).
        ticker.tick().await;
        loop {
            ticker.tick().await;
            run_auto_approval_sweep(&state).await;
        }
    })
}

/// One sweep at the current wall clock, using the default
/// [`AUTO_APPROVAL_DELAY`]. The production entry point the reaper ticks.
pub async fn run_auto_approval_sweep(state: &AppState) {
    run_auto_approval_sweep_at(state, now_secs(), AUTO_APPROVAL_DELAY.as_secs() as i64).await;
}

/// One deterministic sweep: auto-approve every pending `auto_after_delay`
/// proposal submitted at or before `now - delay_secs`. Injecting `now` /
/// `delay_secs` lets a test seed a proposal with a past `created_at` and assert
/// the transition without waiting on wall-clock. Store / delivery errors are
/// logged and skipped -- one bad row never wedges the sweep, and the delivery
/// claim in [`approve_one`] keeps a concurrent human decision (or an
/// overlapping sweep) from double-delivering.
pub async fn run_auto_approval_sweep_at(state: &AppState, now: i64, delay_secs: i64) {
    let cutoff = now.saturating_sub(delay_secs);
    let store = SessionSuggestionStore::new(state.background_db.pool());
    let due = match store.list_pending_due_auto_after_delay(cutoff).await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(error = %err, "auto-approval reaper: failed to list due proposals");
            return;
        }
    };
    for rec in due {
        let tenant_ctx = tenant_ctx_for(&rec.org_id);
        match approve_one(
            state,
            &tenant_ctx,
            ApprovalResolution {
                session_id: &rec.session_id,
                suggestion_id: &rec.id,
                approver_id: AUTO_APPROVAL_APPROVER,
                approver_name: AUTO_APPROVAL_APPROVER,
                edited_body: None,
                auto_after_delay: Some(true),
            },
        )
        .await
        {
            Ok((decided, _marker)) if decided.status == SuggestionStatus::Approved.as_str() => {
                tracing::info!(
                    suggestion_id = %rec.id,
                    session_id = %rec.session_id,
                    "auto-approved proposal after delay elapsed"
                );
            }
            Ok((_queued, _marker)) => tracing::info!(
                suggestion_id = %rec.id,
                session_id = %rec.session_id,
                "auto-approval operation queued durably until session delivery resumes"
            ),
            Err(err) => tracing::warn!(
                suggestion_id = %rec.id,
                error = %err,
                "auto-approval reaper: approve skipped (lost race or delivery error)"
            ),
        }
    }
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
    let store =
        SessionSuggestionStore::for_database(state.db.as_ref(), tenant_ctx.org_id().as_str());
    let existing = store
        .get(suggestion_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load suggestion: {e}")))?
        .filter(|s| s.session_id == session_id)
        .ok_or_else(|| ServerError::NotFound(format!("suggestion {suggestion_id}")))?;

    let decided = store
        .resolve(
            suggestion_id,
            tenant_ctx.org_id().as_str(),
            "dismissed",
            approver_id,
            None,
            reason,
            now_secs(),
        )
        .await
        .map_err(|e| ServerError::Conflict(format!("cannot dismiss suggestion: {e}")))?;

    // A9: resume any requester parked on this held cross-agent message (`--await`)
    // with the negative outcome so it is not left hanging until the timeout.
    resume_awaiting_requester(
        state,
        tenant_ctx,
        &decided,
        ah_notification_routing::ResponsePayload::Text {
            value: match &decided.reason {
                Some(r) => format!("dismissed: {r}"),
                None => "dismissed".to_string(),
            },
        },
    );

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
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let edited = body
        .and_then(|Json(b)| b.edited_body)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let (approver_id, approver_name) = approver_identity(&principal, &headers);

    let (decided, marker) = approve_one(
        &state,
        &tenant_ctx,
        ApprovalResolution {
            session_id: &session_id,
            suggestion_id: &suggestion_id,
            approver_id: &approver_id,
            approver_name: &approver_name,
            edited_body: edited.as_deref(),
            auto_after_delay: None,
        },
    )
    .await?;

    let delivered = decided.status == SuggestionStatus::Approved.as_str();
    Ok(Json(ResolveSuggestionResponse {
        suggestion: record_to_contract(decided),
        delivered,
        attribution: delivered.then_some(marker),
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
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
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
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let (approver_id, approver_name) = approver_identity(&principal, &headers);

    let mut resolved = Vec::new();
    let mut failed = Vec::new();
    for id in &req.ids {
        match approve_one(
            &state,
            &tenant_ctx,
            ApprovalResolution {
                session_id: &session_id,
                suggestion_id: id,
                approver_id: &approver_id,
                approver_name: &approver_name,
                edited_body: None,
                auto_after_delay: None,
            },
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
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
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
    /// `--await`: when the message is held for approval, park this request on
    /// the approver's decision (A9 DB-backed dispatch/await) and return the
    /// decision as `answered` instead of the immediate `held` acknowledgement.
    /// Default `false` preserves the fire-and-forget queue behaviour.
    #[serde(default)]
    pub await_reply: bool,
}

/// Outcome of routing an inbound agent message.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundAgentMessageResponse {
    /// `held` when routed into the approval queue (advisor edge), `delivered`
    /// when delivered directly, `answered` when a parked `--await` request was
    /// resumed by the approver's decision, `rejected` when a runaway guard
    /// tripped.
    pub outcome: String,
    /// The queued proposal id, when held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion_id: Option<String>,
    /// The approver's decision text, when a parked `--await` request resumed
    /// (`outcome == "answered"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
}

/// `POST /api/v1/sessions/{id}/messages` — the single mounted handler for this
/// path, dispatching on the **request body shape**:
///
/// * A [`CrossAgentRequest`](ah_rest_api_contract::cross_agent_messaging::CrossAgentRequest)
///   (the CLI `HttpMessageDispatcher`'s outbound `ah agent command message`,
///   carrying `from_session` + a `recipient` descriptor object) → the M3
///   server-side OUTBOUND cross-agent handler
///   ([`crate::cross_agent_human::handle_cross_agent_request`]), which snapshots
///   the live directory (dev's A8 `LiveDirectorySources`), runs policy against the
///   resolved principal's grants, and dispatches on the resolved path (peer-agent
///   deliver / human Notification-Routing await).
/// * An [`InboundAgentMessageRequest`] (the inbound peer/advisor edge, camelCase
///   `from` + `message`) → the existing [`post_agent_message`] behavior,
///   **byte-for-byte unchanged** (so its A9 `await_reply`/`reply` park/resume
///   still flows).
///
/// The two shapes are disjoint (`recipient` + `from_session` is present only on
/// the M3 body), so the discriminator is unambiguous. Both branches forward the
/// same authenticated [`RequestPrincipal`]; neither reads an authorization header.
#[allow(clippy::too_many_arguments)]
pub async fn post_session_message(
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    axum::Extension(principal): axum::Extension<RequestPrincipal>,
    data_principal: Option<axum::Extension<crate::data_auth::DataPrincipal>>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(raw): Json<serde_json::Value>,
) -> ServerResult<axum::response::Response> {
    use axum::response::IntoResponse;

    // A session sending as itself, by its own capability token (ANC-AREQ7).
    let token_session = match data_principal {
        Some(axum::Extension(crate::data_auth::DataPrincipal::AgentSession {
            session_id: sender,
            ..
        })) => Some(sender),
        _ => None,
    };
    let is_cross_agent = raw.get("recipient").is_some() && raw.get("from_session").is_some();
    if is_cross_agent {
        let request: ah_rest_api_contract::cross_agent_messaging::CrossAgentRequest =
            serde_json::from_value(raw).map_err(|e| {
                ServerError::BadRequest(format!("invalid CrossAgentRequest body: {e}"))
            })?;
        // The token names the sender: the path and the body must name the
        // same session, which the server records from its own record.
        let sender = match token_session {
            Some(sender_id) => {
                if session_id != sender_id || request.from_session != sender_id {
                    return Err(ServerError::BadRequest(
                        "a session's capability token names the sender; the path and \
                         `from_session` must name that session"
                            .to_string(),
                    ));
                }
                let record = state
                    .session_store
                    .get_session(&sender_id)
                    .await
                    .map_err(|error| {
                        ServerError::Internal(format!("look up the sending session: {error}"))
                    })?
                    .ok_or_else(|| {
                        ServerError::DataAuthRequired(
                            "the session capability token's session does not exist".to_string(),
                        )
                    })?;
                Some(crate::session_sender::SenderIdentity::of(&record.session))
            }
            None => None,
        };
        let (status, json) = crate::cross_agent_human::handle_cross_agent_request(
            &state,
            &tenant_ctx,
            principal.0.as_ref(),
            &session_id,
            &headers,
            request,
            sender.as_ref(),
        )
        .await?;
        Ok((status, json).into_response())
    } else {
        if token_session.is_some() {
            // This shape names its sender in its body (`from`); a session
            // sending as itself sends the cross-agent shape, which its token
            // alone names the sender of.
            return Err(ServerError::BadRequest(
                "a session's capability token names the sender; send the cross-agent shape \
                 (`recipient`, `from_session`), which takes no `from`"
                    .to_string(),
            ));
        }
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
/// granted, non-advisory peer message delivers directly as the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`).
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
        fanout: 0,
        max_fanout: 16,
        cross_trust_boundary: false,
    });

    match policy {
        PolicyDecision::HoldForApproval { .. } => {
            // Advisor edge: enqueue as a proposal — it does NOT reach the agent.
            let id = uuid::Uuid::new_v4().to_string();
            let correlation = uuid::Uuid::new_v4().to_string();
            let store = SessionSuggestionStore::for_database(
                state.db.as_ref(),
                tenant_ctx.org_id().as_str(),
            );
            let created = store
                .create(&NewSessionSuggestion {
                    id: id.clone(),
                    session_id: session_id.clone(),
                    org_id: tenant_ctx.org_id().as_str().to_string(),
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

            // A9: an `--await` requester parks on the approver's decision. The
            // notification was just dispatched to the escalation-resolved
            // approver above; here we register a oneshot on the shared
            // `PendingAwaitRegistry` (the same in-process response channel
            // `NotificationRouter::publish_and_await` drives) keyed by the
            // proposal id and block until an approver resolves it. On timeout /
            // cancellation we fall back to the queued `held` outcome so the
            // requester is never wedged. `--await=false` (default) skips the
            // park entirely — the fire-and-forget queue behaviour is unchanged.
            if req.await_reply {
                if let Some(reply) =
                    park_held_message_for_reply(&state, &tenant_ctx, &created.id).await
                {
                    return Ok((
                        StatusCode::OK,
                        Json(InboundAgentMessageResponse {
                            outcome: "answered".to_string(),
                            suggestion_id: Some(created.id),
                            reply: Some(reply),
                        }),
                    ));
                }
            }
            Ok((
                StatusCode::ACCEPTED,
                Json(InboundAgentMessageResponse {
                    outcome: "held".to_string(),
                    suggestion_id: Some(created.id),
                    reply: None,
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
                    reply: None,
                }),
            ))
        }
        PolicyDecision::Reject { reason } => Err(ServerError::Forbidden(format!(
            "cross-agent message rejected: {reason:?}"
        ))),
    }
}
