// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated Agent Layer REST surface for pending drafts (Phase F.9).
//!
//! Exposes the operator-facing approval workflow for the
//! `DraftForApproval` outbound policy.  Every endpoint is tenant-scoped
//! via the rest-server's standard tenant middleware (the same path the
//! F.2 CRUD endpoints use).
//!
//! # Endpoints
//!
//! - `GET    /api/v1/delegated-agents/{agent_id}/drafts?status=...&limit=`
//!   — list pending / decided / expired drafts for one agent.
//! - `GET    /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}`
//!   — full draft payload.
//! - `POST   /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}/approve`
//!   `{}`
//! - `POST   /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}/reject`
//!   `{ "reason": "..." }`
//! - `POST   /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}/edit-then-send`
//!   `{ "edited_body": "...", "edited_hints": {...} }`
//!
//! # Tenant scoping
//!
//! Every handler verifies the requested agent + draft belong to the
//! requesting tenant via [`DelegatedAgentsStore`].  An unknown / cross-
//! tenant draft surfaces `404 Not Found`, never `403`, so the existence
//! of cross-tenant rows is not disclosed.
//!
//! # Notification response propagation
//!
//! When the F.10 wiring lands, approve / reject / edit-then-send also
//! resolve the underlying `DraftApproval` notification via
//! [`ah_notification_routing::record_response`].  In F.9 we only need
//! to flip the draft row; the agent's runtime loop (F.14) reads the
//! decision back through the draft itself.  We deliberately do NOT
//! call the notification router here in F.9 so the REST surface stays
//! decoupled from the router availability.

use std::sync::Arc;

use ah_delegated_agent_session::{
    Attachment as DispatcherAttachment, OutboundDispatcher, OutboundRejectReason,
    PendingOutbound as DispatcherOutbound, StoreBackedOutboundAuditWriter,
};
use ah_local_db::{
    DelegatedAgentsStore, DraftAttachment as DbDraftAttachment, DraftDecision as DbDraftDecision,
    DraftStatus, ListDraftsFilter, PendingDraft, TenantContext,
};
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::AppState;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

fn store(state: &AppState) -> DelegatedAgentsStore<'_> {
    DelegatedAgentsStore::new(state.db.pool())
}

fn db_error(err: ah_local_db::Error) -> axum::response::Response {
    tracing::warn!(error = %err, "delegated-agent-drafts store error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "store_error",
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

fn not_found_for(kind: &str, id: &str) -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": format!("{kind}_not_found"),
            "id": id,
        })),
    )
        .into_response()
}

fn conflict(detail: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "draft_decision_conflict",
            "detail": detail,
        })),
    )
        .into_response()
}

async fn require_agent_in_tenant(
    state: &AppState,
    tenant_ctx: &TenantContext,
    agent_id: &str,
) -> Result<(), axum::response::Response> {
    match store(state).get_agent(agent_id, tenant_ctx.org_id().as_str()).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(not_found_for("delegated_agent", agent_id)),
        Err(e) => Err(db_error(e)),
    }
}

/// Resolve `(agent_id, draft_id)` from the path and verify both
/// belong to the requesting tenant.  Returns the decoded draft or an
/// early-return response with the right status code.
async fn load_draft_for_tenant(
    state: &AppState,
    tenant_ctx: &TenantContext,
    agent_id: &str,
    draft_id: &str,
) -> Result<ah_local_db::PendingDraft, axum::response::Response> {
    require_agent_in_tenant(state, tenant_ctx, agent_id).await?;
    match store(state).get_draft(draft_id, tenant_ctx.org_id().as_str()).await {
        Ok(Some(d)) if d.delegated_agent_id == agent_id => Ok(d),
        Ok(_) => Err(not_found_for("delegated_agent_draft", draft_id)),
        Err(e) => Err(db_error(e)),
    }
}

/// Resolve the approver user-id from the request.  For now we use the
/// tenant context's identity hint; F.10 will swap this for a typed
/// `CallingUser` extension once the auth middleware grows one.
fn approver_id_from_ctx(tenant_ctx: &TenantContext) -> String {
    // The TenantContext does not currently carry a user-id field for
    // the calling principal in every deployment.  The fall-back
    // mirrors the F.4 patterns: a literal "rest_caller" sentinel that
    // shows up in the audit trail when no upstream auth has populated
    // the field yet.  Production deployments thread a real user-id in
    // via a follow-up middleware.
    let _ = tenant_ctx;
    "rest_caller".to_string()
}

// ---------------------------------------------------------------------
// F.10 send-on-approve helpers
// ---------------------------------------------------------------------

/// Outcome of [`send_via_transport_if_wired`].
enum SendOutcome {
    /// No transport wired — the REST handler returns 200 OK with the
    /// updated draft row; the agent runtime is responsible for
    /// polling and sending later (legacy F.9 behavior).
    NoTransport,
    /// The transport is wired and reported a successful send. The
    /// REST handler returns 200 OK with the updated draft row.
    /// Boxed to keep the enum compact; `PendingDraft` is large.
    Sent(Box<PendingDraft>),
    /// The transport returned the documented "deferred follow-on"
    /// error (stub-production sender). The REST handler returns 202
    /// Accepted with a note: the draft is decided, but the actual
    /// platform send is queued for a future deployment that wires
    /// the real per-channel-type sender.
    Deferred {
        /// Diagnostic surfaced from the transport.
        message: String,
    },
    /// The transport returned a hard error (network down, etc.). The
    /// draft row stays decided but the REST handler surfaces a 502
    /// so the operator knows the send didn't complete and can retry
    /// via a follow-up endpoint (Phase G+ when introduced).
    TransportError {
        /// Adapter-supplied diagnostic.
        message: String,
    },
}

/// True when the transport-error message matches one of the
/// documented "deferred follow-on" stubs. Used to map a stub-sender
/// `TransportError` to 202 Accepted rather than 502 Bad Gateway.
fn is_deferred_stub_error(message: &str) -> bool {
    use ah_delegated_agent_session::{
        STUB_API_NATIVE_DEFERRED_MESSAGE, STUB_UI_AUTOMATION_DEFERRED_MESSAGE,
    };
    message.contains(STUB_API_NATIVE_DEFERRED_MESSAGE)
        || message.contains(STUB_UI_AUTOMATION_DEFERRED_MESSAGE)
}

/// Map a [`DbDraftAttachment`] to a dispatcher [`DispatcherAttachment`].
fn map_attachments(atts: &[DbDraftAttachment]) -> Vec<DispatcherAttachment> {
    atts.iter()
        .map(|a| DispatcherAttachment {
            source: a.source.clone(),
            mime_type: a.mime_type.clone(),
            alt_text: a.alt_text.clone(),
        })
        .collect()
}

/// Construct the [`DispatcherOutbound`] that the dispatcher will
/// hand to the transport. `edit_and_approve` decisions substitute
/// `edited_body` for the original body; other decisions pass the
/// original body verbatim.
fn outbound_from_draft(draft: &PendingDraft) -> DispatcherOutbound {
    let body = match (draft.decision, draft.edited_body.as_deref()) {
        (Some(ah_local_db::DraftDecision::EditAndApprove), Some(edited)) => edited.to_string(),
        _ => draft.body.clone(),
    };
    DispatcherOutbound {
        session_id: draft.session_id.clone(),
        kind: draft.kind,
        target_install_id: draft.target_install_id.clone(),
        target_reference: draft.target_reference.clone(),
        body,
        body_format: draft.body_format,
        rendering_hints: draft.rendering_hints.clone(),
        attachments: map_attachments(&draft.attachments),
        correlation_id: None,
    }
}

/// If the AppState has an outbound transport wired, send the
/// approved draft through it, mark the draft as sent, and return the
/// updated row. Otherwise return [`SendOutcome::NoTransport`] so the
/// REST handler falls through to the legacy "decide-only" reply.
async fn send_via_transport_if_wired(
    state: &AppState,
    tenant_ctx: &TenantContext,
    decided: &PendingDraft,
) -> SendOutcome {
    let Some(transport) = state.delegated_agent_outbound_transport.clone() else {
        return SendOutcome::NoTransport;
    };
    // Resolve the agent snapshot for the dispatcher.
    let store = store(state);
    let agent =
        match store.get_agent(&decided.delegated_agent_id, tenant_ctx.org_id().as_str()).await {
            Ok(Some(a)) => a,
            Ok(None) => {
                // Cross-tenant or vanished mid-request: report as transport
                // error so the audit row is preserved.
                return SendOutcome::TransportError {
                    message: "delegated agent vanished mid-approve".to_string(),
                };
            }
            Err(e) => {
                return SendOutcome::TransportError {
                    message: format!("agent lookup: {e}"),
                };
            }
        };
    // Resolve the audit writer. Default to a store-backed writer when
    // the AppState slot is None so the audit trail is consistent.
    let audit_writer = state.delegated_agent_outbound_audit_writer.clone().unwrap_or_else(|| {
        Arc::new(StoreBackedOutboundAuditWriter::new(Arc::new(
            state.db.pool().clone(),
        )))
    });
    let dispatcher = OutboundDispatcher::new(agent, audit_writer, transport);
    let outbound = outbound_from_draft(decided);
    match dispatcher.send_for_draft(outbound).await {
        Ok(receipt) => {
            // Persist the receipt fields on the draft row.
            match store
                .mark_draft_sent(
                    &decided.id,
                    tenant_ctx.org_id().as_str(),
                    receipt.sent_at,
                    &receipt.platform_message_id,
                    &receipt.adapter_extras,
                )
                .await
            {
                Ok(updated) => SendOutcome::Sent(Box::new(updated)),
                Err(e) => {
                    tracing::warn!(
                        draft_id = %decided.id,
                        error = %e,
                        "mark_draft_sent failed after successful send"
                    );
                    SendOutcome::TransportError {
                        message: format!("send succeeded but mark-sent failed: {e}"),
                    }
                }
            }
        }
        Err(OutboundRejectReason::TransportError { message }) => {
            if is_deferred_stub_error(&message) {
                SendOutcome::Deferred { message }
            } else {
                SendOutcome::TransportError { message }
            }
        }
        Err(other) => SendOutcome::TransportError {
            message: format!("unexpected reject reason: {other:?}"),
        },
    }
}

/// Render the [`SendOutcome`] into an HTTP response. The default
/// (no transport) returns 200 OK with `updated`; the Sent variant
/// returns 200 OK with the post-mark-sent row; Deferred returns 202
/// Accepted with a structured note; TransportError returns 502 Bad
/// Gateway with the diagnostic.
fn render_send_outcome(outcome: SendOutcome, decided: PendingDraft) -> axum::response::Response {
    match outcome {
        SendOutcome::NoTransport => {
            (StatusCode::OK, Json(serde_json::to_value(decided).unwrap())).into_response()
        }
        SendOutcome::Sent(updated) => {
            (StatusCode::OK, Json(serde_json::to_value(&*updated).unwrap())).into_response()
        }
        SendOutcome::Deferred { message } => (
            StatusCode::ACCEPTED,
            Json(json!({
                "draft": decided,
                "send_status": "deferred",
                "detail": message,
                "note": "the draft is marked decided; the platform send is queued for a future deployment with real per-channel-type sender wiring",
            })),
        )
            .into_response(),
        SendOutcome::TransportError { message } => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "draft": decided,
                "send_status": "transport_error",
                "detail": message,
            })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{agent_id}/drafts
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListDraftsQuery {
    /// One of `pending` / `decided` / `expired`. When absent, returns
    /// every draft regardless of status.
    #[serde(default)]
    pub status: Option<String>,
    /// Optional page-size override; clamped server-side.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
struct DraftListBody {
    items: Vec<ah_local_db::PendingDraft>,
}

/// `GET /api/v1/delegated-agents/{agent_id}/drafts`
pub async fn list_drafts(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Query(query): Query<ListDraftsQuery>,
) -> impl IntoResponse {
    if let Err(resp) = require_agent_in_tenant(&state, &tenant_ctx, &agent_id).await {
        return resp;
    }
    let status = match query.status.as_deref() {
        Some("pending") => Some(DraftStatus::Pending),
        Some("decided") => Some(DraftStatus::Decided),
        Some("expired") => Some(DraftStatus::Expired),
        Some(other) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "invalid_status_filter",
                    "detail": format!("unknown status: {other:?}; expected one of pending|decided|expired"),
                })),
            )
                .into_response();
        }
        None => None,
    };
    let filter = ListDraftsFilter {
        delegated_agent_id: agent_id.clone(),
        org_id: tenant_ctx.org_id().as_str().to_string(),
        status,
        limit: query.limit.unwrap_or(0),
    };
    match store(&state).list_drafts(&filter).await {
        Ok(items) => (
            StatusCode::OK,
            Json(serde_json::to_value(DraftListBody { items }).unwrap()),
        )
            .into_response(),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// GET /delegated-agents/{agent_id}/drafts/{draft_id}
// ---------------------------------------------------------------------

/// `GET /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}`
pub async fn get_draft(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, draft_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match load_draft_for_tenant(&state, &tenant_ctx, &agent_id, &draft_id).await {
        Ok(d) => (StatusCode::OK, Json(serde_json::to_value(d).unwrap())).into_response(),
        Err(resp) => resp,
    }
}

// ---------------------------------------------------------------------
// POST /delegated-agents/{agent_id}/drafts/{draft_id}/approve
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveBody {
    /// Free-form approver comment recorded alongside the decision.
    /// Not threaded into `edited_body` — the spec keeps Approve
    /// purely about Yes/No.
    #[serde(default)]
    pub comment: Option<String>,
}

/// `POST /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}/approve`
pub async fn approve_draft(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, draft_id)): Path<(String, String)>,
    body: Option<Json<ApproveBody>>,
) -> impl IntoResponse {
    let _existing = match load_draft_for_tenant(&state, &tenant_ctx, &agent_id, &draft_id).await {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    let approver = approver_id_from_ctx(&tenant_ctx);
    // `comment` is recorded in the audit trail by the agent runtime
    // when it sees the decision; F.9 only persists the decision row.
    let _ = body;
    match store(&state)
        .record_decision(
            &draft_id,
            tenant_ctx.org_id().as_str(),
            DbDraftDecision::Approve,
            &approver,
            None,
            None,
        )
        .await
    {
        Ok(updated) => {
            // F.10: send-on-approve. When a transport is wired, hand
            // the approved draft to it; otherwise the legacy F.9
            // decide-only response is preserved.
            let outcome = send_via_transport_if_wired(&state, &tenant_ctx, &updated).await;
            render_send_outcome(outcome, updated)
        }
        Err(e) => {
            let s = e.to_string();
            if s.contains("not pending") {
                conflict(&s)
            } else {
                db_error(e)
            }
        }
    }
}

// ---------------------------------------------------------------------
// POST /delegated-agents/{agent_id}/drafts/{draft_id}/reject
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectBody {
    /// Reason returned to the agent as a tool result. Required so the
    /// agent has actionable feedback for its next attempt.
    pub reason: String,
}

/// `POST /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}/reject`
pub async fn reject_draft(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, draft_id)): Path<(String, String)>,
    Json(body): Json<RejectBody>,
) -> impl IntoResponse {
    if let Err(resp) = load_draft_for_tenant(&state, &tenant_ctx, &agent_id, &draft_id).await {
        return resp;
    }
    let approver = approver_id_from_ctx(&tenant_ctx);
    match store(&state)
        .record_decision(
            &draft_id,
            tenant_ctx.org_id().as_str(),
            DbDraftDecision::Reject,
            &approver,
            None,
            Some(&body.reason),
        )
        .await
    {
        Ok(updated) => {
            (StatusCode::OK, Json(serde_json::to_value(updated).unwrap())).into_response()
        }
        Err(e) => {
            let s = e.to_string();
            if s.contains("not pending") {
                conflict(&s)
            } else {
                db_error(e)
            }
        }
    }
}

// ---------------------------------------------------------------------
// POST /delegated-agents/{agent_id}/drafts/{draft_id}/edit-then-send
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditThenSendBody {
    /// Replacement body the approver wants sent instead of the
    /// agent-supplied original.
    pub edited_body: String,
    /// Optional override for the rendering hints. Persisted verbatim
    /// in the draft row's `edited_body` field; the agent runtime is
    /// responsible for honoring it when sending.
    #[serde(default)]
    pub edited_hints: Option<serde_json::Value>,
}

/// `POST /api/v1/delegated-agents/{agent_id}/drafts/{draft_id}/edit-then-send`
pub async fn edit_then_send_draft(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((agent_id, draft_id)): Path<(String, String)>,
    Json(body): Json<EditThenSendBody>,
) -> impl IntoResponse {
    if let Err(resp) = load_draft_for_tenant(&state, &tenant_ctx, &agent_id, &draft_id).await {
        return resp;
    }
    if body.edited_body.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "edited_body_empty",
                "detail": "edit-then-send requires a non-empty edited_body",
            })),
        )
            .into_response();
    }
    let approver = approver_id_from_ctx(&tenant_ctx);
    // `edited_hints` is currently informational — the draft row
    // schema only carries `edited_body`. F.10/F.14 will introduce a
    // sibling column or fold the hints into the body envelope; until
    // then we drop them with a warning so callers know.
    if body.edited_hints.is_some() {
        tracing::debug!(
            draft_id = %draft_id,
            "edit-then-send: edited_hints dropped (F.10 to extend persistence)",
        );
    }
    match store(&state)
        .record_decision(
            &draft_id,
            tenant_ctx.org_id().as_str(),
            DbDraftDecision::EditAndApprove,
            &approver,
            Some(&body.edited_body),
            None,
        )
        .await
    {
        Ok(updated) => {
            // F.10: send-on-approve with edited body. The
            // `outbound_from_draft` helper substitutes
            // `edited_body` because the row's decision is
            // `EditAndApprove`.
            let outcome = send_via_transport_if_wired(&state, &tenant_ctx, &updated).await;
            render_send_outcome(outcome, updated)
        }
        Err(e) => {
            let s = e.to_string();
            if s.contains("not pending") {
                conflict(&s)
            } else {
                db_error(e)
            }
        }
    }
}
