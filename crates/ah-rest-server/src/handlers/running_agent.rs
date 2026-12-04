// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC32 — REST endpoints that dispatch into the unified `RunningAgent`
//! trait.
//!
//! New routes:
//!
//! - `POST /api/v1/sessions/{id}/input` — typed agent input
//!   (`AgentInput::Prompt | Keystrokes | AcpRequest`).
//! - `POST /api/v1/sessions/{id}/model` — `{ "modelId": "..." }`.
//! - `POST /api/v1/sessions/{id}/permissions/{req_id}` — `{ "allow": bool }`.
//!
//! The pre-existing `POST /api/v1/sessions/{id}/stop` and
//! `POST /api/v1/sessions/{id}/prompt` endpoints continue to operate.
//! The new `/input` route is the typed superset that
//! [`ah_running_agent::RemoteRunningAgent`] talks to.
//!
//! Session-Lifecycle **M1**: `POST /api/v1/sessions/{id}/input` no longer
//! merely logs the request. A `Prompt` input is dispatched through the unified
//! [`ah_running_agent::Session::deliver`] entry point (via
//! [`crate::session_delivery::deliver_to_session`]) so it reaches the live
//! agent when the session is `Live`, or resumes the session and delivers the
//! queued message when it is `Dormant` — and is persisted to the durable inbox
//! either way. `set_model` / `permissions` remain request-envelope logs until
//! the in-process `RunningAgent` registry lands (SC32 follow-up).

use crate::ServerResult;
use crate::error::ServerError;
use crate::handlers::sessions::{require_tenant_session, require_tenant_session_row};
use crate::middleware::tenant::RequestPrincipal;
use crate::models::InternalSession;
use crate::session_delivery::deliver_to_session_as;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    CallerAuthority, ParticipantAuthzError, PromptFrom, SessionEvent, SessionLogLevel,
    authorize_prompt_from,
};
use ah_running_agent::{AgentInput, SessionDeliverer};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};

/// Request body for `POST /sessions/{id}/input`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentInputRequest {
    /// Typed input payload. Matches [`AgentInput`] on the wire.
    #[serde(flatten)]
    pub input: AgentInput,
    /// Additive optional sender identity (Multi-Participant-Sessions M0).
    /// Omitting it attributes the delivery to the authenticated caller
    /// (back-compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<PromptFrom>,
}

/// Map a participant-authorization failure onto the REST error surface: an
/// unknown `kind` is a client error (bad request); an unauthorized identity or
/// a kind the credential may not assert is forbidden.
pub(crate) fn map_participant_authz_error(err: ParticipantAuthzError) -> ServerError {
    match err {
        ParticipantAuthzError::UnknownKind(_) => ServerError::BadRequest(err.to_string()),
        ParticipantAuthzError::Unauthorized { .. } | ParticipantAuthzError::KindNotPermitted(_) => {
            ServerError::Forbidden(err.to_string())
        }
    }
}

/// Build the **non-privileged** caller authority for the no-identity-plane path:
/// the authenticated principal is the tenant identity and it may only speak as
/// itself. This is the pre-existing OSS / single-user behavior, retained as the
/// fallback for requests that carry no cryptographic principal (default tenant),
/// and as the fail-closed default on a real tenant with no principal.
pub(crate) fn caller_authority(tenant_ctx: &TenantContext) -> CallerAuthority {
    CallerAuthority::user(tenant_ctx.org_id().to_string())
}

/// Build the caller's attribution authority for a delivery request, sourcing the
/// privileged decision and the caller's identity **only** from the request's
/// cryptographic principal ([`RequestPrincipal`], populated solely from a
/// validated Bearer JWT by [`crate::middleware::tenant::tenant_middleware`]) —
/// **never** from any `x-ah-*` header.
///
/// * **No authenticated principal** (single-user / OSS default tenant, SDK-token
///   or hosted-cookie flows that carry no JWT claims) → the pre-existing
///   non-privileged tenant-identity caller ([`caller_authority`]): byte-for-byte
///   today's OSS behavior, and fail-closed on a real tenant (a caller that
///   cannot speak on behalf of anyone but the tenant identity).
/// * **An authenticated principal** → its org-context authority is resolved,
///   header-free, from the JWT claims + the session's project + workspace root
///   via [`crate::grantee_resolver::GranteeResolver`]. The caller is
///   **privileged** — allowed to assert a `channel`/`manager`/`agent`
///   attribution on behalf of another identity — iff the resolved authority is
///   `authenticated`, identity-bound, and
///   `holds(RequestCategory::TaskSteer)` for that project.
///   The attribution identity is the JWT subject `claims.sub`.
///
/// Because the privilege bit and the identity both derive from `claims`, a
/// client cannot self-certify authority through request headers.
pub(crate) async fn request_caller_authority(
    state: &AppState,
    principal: &RequestPrincipal,
    tenant_ctx: &TenantContext,
    session: &InternalSession,
) -> CallerAuthority {
    // No cryptographic principal → non-privileged tenant identity. Preserves the
    // OSS default-tenant path and fails closed on a real tenant.
    let Some(claims) = principal.0.as_ref() else {
        return caller_authority(tenant_ctx);
    };

    let workspace_root = std::path::Path::new(session.session.workspace.mount_path.as_str());
    // Prefer the session's own project; fall back to the principal's project
    // claim (mirrors `handlers::sharing::resolve_grantee`).
    let project = session.session.project_id.as_deref().or(claims.project_id.as_deref());
    let (_role, authority) = state
        .grantee_resolver
        .resolve(Some(claims), tenant_ctx, project, Some(workspace_root))
        .await;

    // Privileged ⇔ an authenticated identity that holds `task.steer` for the
    // session's project (the Manager / channel-bridge authority under org
    // policy). The attribution identity is always the JWT subject.
    if authority.authenticated
        && authority.bound_identity
        && authority.holds(RequestCategory::TaskSteer)
    {
        CallerAuthority::privileged(claims.sub.clone())
    } else {
        CallerAuthority::user(claims.sub.clone())
    }
}

/// Authorize a `from` object for a request against the principal-derived caller
/// authority, mapping any refusal onto the REST error surface. Shared by the
/// `/prompt` and `/input` handlers. See [`request_caller_authority`] for the
/// privileged-surface definition (JWT-sourced, header-free).
pub(crate) async fn authorize_prompt_from_for_request(
    state: &AppState,
    principal: &RequestPrincipal,
    tenant_ctx: &TenantContext,
    session: &InternalSession,
    from: &PromptFrom,
) -> ServerResult<ah_rest_api_contract::Participant> {
    authorize_prompt_from(
        &request_caller_authority(state, principal, tenant_ctx, session).await,
        Some(from),
    )
    .map_err(map_participant_authz_error)
}

/// Authorize a `from` object for the given tenant caller (non-privileged tenant
/// identity), mapping any refusal onto the REST error surface. Retained as the
/// regression guard for the no-identity-plane path; request handlers use
/// [`authorize_prompt_from_for_request`], which reduces to this when the request
/// carries no cryptographic principal.
#[cfg(test)]
pub(crate) fn authorize_prompt_from_for_caller(
    tenant_ctx: &TenantContext,
    from: &PromptFrom,
) -> ServerResult<ah_rest_api_contract::Participant> {
    authorize_prompt_from(&caller_authority(tenant_ctx), Some(from))
        .map_err(map_participant_authz_error)
}

/// Response body for `POST /sessions/{id}/input`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentInputResponse {
    pub session_id: String,
    pub accepted: bool,
}

/// Handler: `POST /api/v1/sessions/{id}/input`.
pub async fn post_input(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<RunningAgentInputRequest>,
) -> ServerResult<Json<RunningAgentInputResponse>> {
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    // Session-Lifecycle M1: a `Prompt` is dispatched through the unified
    // `Session::deliver` entry point — pushed to the live agent when the
    // session is `Live`, or used to resume a `Dormant` session and consumed by
    // the resumed process — and persisted to the durable inbox either way. The
    // caller does not need to know whether a process is alive.
    if let AgentInput::Prompt(text) = &payload.input {
        // Multi-Participant-Sessions M0: authorize the additive `from` object
        // against the caller's credential. Omitting it preserves today's
        // behavior (attribute to the caller, coarse `Human` deliverer).
        let participant = match payload.from.as_ref() {
            Some(from) => Some(
                authorize_prompt_from_for_request(&state, &principal, &tenant_ctx, &internal, from)
                    .await?,
            ),
            None => None,
        };
        deliver_to_session_as(
            state.session_store.clone(),
            state.task_controller.clone(),
            None,
            &session_id,
            internal.session.status,
            text,
            SessionDeliverer::Human,
            participant,
        )
        .await?;
        return Ok(Json(RunningAgentInputResponse {
            session_id,
            accepted: true,
        }));
    }

    // Non-prompt inputs (keystrokes / raw ACP requests) are not part of the M1
    // unified-delivery contract; surface the request envelope on the event
    // stream until the in-process RunningAgent registry lands (SC32 follow-up).
    let summary = match &payload.input {
        AgentInput::Prompt(_) => unreachable!("handled above"),
        AgentInput::Keystrokes(b) => format!("keystrokes: {} bytes", b.len()),
        AgentInput::AcpRequest(v) => {
            let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("<unknown>");
            format!("acp request: {}", method)
        }
    };
    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                format!("RunningAgent input received: {}", summary),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("failed to record input event: {e}")))?;
    Ok(Json(RunningAgentInputResponse {
        session_id,
        accepted: true,
    }))
}

/// Request body for `POST /sessions/{id}/model`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentSetModelRequest {
    #[serde(rename = "modelId")]
    pub model_id: String,
}

/// Response body for `POST /sessions/{id}/model`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAgentSetModelResponse {
    pub session_id: String,
    #[serde(rename = "modelId")]
    pub model_id: String,
    pub accepted: bool,
}

/// Handler: `POST /api/v1/sessions/{id}/model`.
pub async fn post_set_model(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<RunningAgentSetModelRequest>,
) -> ServerResult<Json<RunningAgentSetModelResponse>> {
    let model_id = payload.model_id.trim();
    if model_id.is_empty() {
        return Err(ServerError::BadRequest("modelId cannot be empty".into()));
    }
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    state
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                format!("RunningAgent set_model: {model_id}"),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("failed to record set_model event: {e}")))?;
    Ok(Json(RunningAgentSetModelResponse {
        session_id,
        model_id: model_id.to_string(),
        accepted: true,
    }))
}

pub use ah_rest_api_contract::{RunningAgentPermissionRequest, RunningAgentPermissionResponse};

/// Handler: `POST /api/v1/sessions/{id}/permissions/{req_id}`.
pub async fn post_respond_permission(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(authenticated): Extension<crate::middleware::tenant::AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((session_id, req_id)): Path<(String, String)>,
    Json(payload): Json<RunningAgentPermissionRequest>,
) -> ServerResult<Json<RunningAgentPermissionResponse>> {
    // The gate is answered as the session feedback respond route answers it
    // with `confirm` (specs/REST-Service/API.md § Answer a held question, the
    // proposed amendment of 2026-11-30): `allow` picks the gate's allow-once
    // option, `!allow` its reject-once option, and the recorder types it. A
    // feedback request's confirmation reads `confirmed`, so both are sent.
    let answer = ah_rest_api_contract::RespondToFeedbackRequest {
        response: serde_json::json!({"confirm": payload.allow, "confirmed": payload.allow}),
        comment: None,
    };
    let Json(outcome) = crate::handlers::session_question_answer::respond_to_session_question(
        Extension(tenant_ctx),
        Extension(principal),
        Extension(authenticated),
        State(state),
        Path((session_id.clone(), req_id.clone())),
        Json(answer),
    )
    .await?;
    let text = |key: &str| outcome.get(key).and_then(|v| v.as_str()).map(str::to_string);
    Ok(Json(RunningAgentPermissionResponse {
        session_id,
        req_id,
        allow: payload.allow,
        accepted: outcome.get("accepted").and_then(serde_json::Value::as_bool).unwrap_or(false),
        reason: text("reason"),
        message: text("message"),
    }))
}

/// Response body of `POST /api/v1/sessions/{id}/interrupt`
/// (`specs/REST-Service/API.md` § Interrupt the Current Turn).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterruptTurnResponse {
    pub session_id: String,
    /// Whether the session's ACP client or recorder took the interrupt. Not
    /// a promise that the agent stopped: its return to the prompt shows on
    /// the session's event stream.
    pub accepted: bool,
    /// Why nothing took the interrupt: `not_running`, `no_recorder` or
    /// `not_interruptible`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A sentence for the person who asked, beside `reason`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Handler: `POST /api/v1/sessions/{id}/interrupt`. Interrupts the agent's
/// current turn and keeps the session; a session with no turn under way is
/// refused without asking the controller.
pub async fn post_interrupt(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<InterruptTurnResponse>> {
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let refused = |reason: &str, message: &str| {
        Json(InterruptTurnResponse {
            session_id: session_id.clone(),
            accepted: false,
            reason: Some(reason.to_string()),
            message: Some(message.to_string()),
        })
    };
    if internal.session.status != ah_rest_api_contract::SessionStatus::Running {
        return Ok(refused(
            "not_running",
            "The session has no turn under way, so there is nothing to interrupt.",
        ));
    }
    let Some(controller) = state.task_controller.as_ref() else {
        return Ok(refused(
            "no_recorder",
            "This server runs no sessions, so nothing can take the interrupt.",
        ));
    };
    Ok(match controller.interrupt_turn(&session_id).await {
        crate::dependencies::TurnInterrupt::Taken => Json(InterruptTurnResponse {
            session_id,
            accepted: true,
            reason: None,
            message: None,
        }),
        crate::dependencies::TurnInterrupt::NoRecorder => refused(
            "no_recorder",
            "No recorder of the session is connected, so nothing can take the interrupt.",
        ),
        crate::dependencies::TurnInterrupt::NotInterruptible => refused(
            "not_interruptible",
            "The session's agent has no known way to be interrupted.",
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn input_request_round_trips_prompt() {
        let body = serde_json::json!({"kind": "prompt", "payload": "hello"});
        let parsed: RunningAgentInputRequest = serde_json::from_value(body).expect("parse");
        match parsed.input {
            AgentInput::Prompt(s) => assert_eq!(s, "hello"),
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn input_request_round_trips_keystrokes() {
        let body = serde_json::json!({"kind": "keystrokes", "payload": [27, 91, 65]});
        let parsed: RunningAgentInputRequest = serde_json::from_value(body).expect("parse");
        match parsed.input {
            AgentInput::Keystrokes(b) => assert_eq!(b, vec![27, 91, 65]),
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn input_request_round_trips_acp_request() {
        let body = serde_json::json!({
            "kind": "acp_request",
            "payload": { "jsonrpc": "2.0", "method": "session/load" }
        });
        let parsed: RunningAgentInputRequest = serde_json::from_value(body).expect("parse");
        match parsed.input {
            AgentInput::AcpRequest(v) => {
                assert_eq!(
                    v.get("method").and_then(|m| m.as_str()),
                    Some("session/load")
                );
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    /// Multi-Participant-Sessions M0 verification
    /// (`test_prompt_from_field_authorized_and_back_compatible`): the REST-layer
    /// authorization of the additive `from` object.
    ///
    /// - Omitting `from` attributes the delivery to the authenticated caller
    ///   unchanged (back-compatible, `Owner`).
    /// - A `from` identity the caller is not authorized for is rejected
    ///   (Forbidden).
    /// - An authorized `from` (the caller speaking as itself) is recorded as
    ///   that participant.
    ///
    /// @tag session-sharing
    /// @tag multi-participant
    /// @spec specs/Multi-Participant-Sessions.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_prompt_from_field_authorized_and_back_compatible() {
        use ah_rest_api_contract::{ParticipantKind, PromptFrom};

        let tenant = TenantContext::default();
        let principal = tenant.org_id().to_string();

        // `from` omitted → attributed to the caller as Owner (unchanged).
        let caller = caller_authority(&tenant);
        let owner = ah_rest_api_contract::authorize_prompt_from(&caller, None)
            .expect("omitting from is always allowed");
        assert_eq!(owner.kind, ParticipantKind::Owner);
        assert_eq!(owner.participant_id, principal);

        // Authorized: the caller speaking on behalf of itself is recorded as
        // that participant.
        let ok = PromptFrom {
            kind: None,
            on_behalf_of: Some(principal.clone()),
            display_name: None,
        };
        let resolved =
            authorize_prompt_from_for_caller(&tenant, &ok).expect("self-attribution is authorized");
        assert_eq!(resolved.participant_id, principal);

        // Rejected: an identity the caller is not authorized for is Forbidden,
        // and the session is untouched (the handler returns before delivery).
        let unauthorized = PromptFrom {
            kind: None,
            on_behalf_of: Some(format!("{principal}-someone-else")),
            display_name: None,
        };
        let err = authorize_prompt_from_for_caller(&tenant, &unauthorized)
            .expect_err("impersonating another identity is rejected");
        assert!(
            matches!(err, ServerError::Forbidden(_)),
            "expected Forbidden, got {err:?}"
        );

        // A non-owner kind asserted by a plain user credential is also rejected.
        let privileged_kind = PromptFrom {
            kind: Some("manager".to_string()),
            on_behalf_of: None,
            display_name: None,
        };
        let err = authorize_prompt_from_for_caller(&tenant, &privileged_kind)
            .expect_err("a plain caller may not assert a Manager delivery");
        assert!(matches!(err, ServerError::Forbidden(_)));
    }
}
