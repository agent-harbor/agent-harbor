// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-demand context breakdown's routes
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4; `specs/REST-Service/API.md`
//! § Context Breakdown and § Remote LLM Proxy):
//!
//! - `GET /api/v1/sessions/{id}/context-breakdown[?requestId=][&refresh=]`
//!   ([`get_context_breakdown`]): the viewer's ask;
//! - `GET /api/v1/llm-proxy/context-requests[?wait=]`
//!   ([`get_context_requests`]) and
//!   `POST /api/v1/llm-proxy/context-requests/{id}` ([`post_context_answer`]):
//!   the proxy's poll and answer (service token with `llm-usage:write`).
//!
//! The breakdown is computed **where the plaintext is**; this server only
//! authorizes and forwards. For a session a remote proxy serves, the hub
//! queues the ask for that proxy ([`crate::context_asks`]). For a session this
//! host's own capture serves (local MITM), the daemon asks the capture process
//! over its owner-only channel (`llm_api_proxy::context_breakdown::local`). The
//! hub and the daemon keep, cache and log no answer.
//!
//! **Authorization** is that of the session's usage records
//! ([`crate::proxy_usage`], LRC-AREQ1): for a session the hub holds a row for,
//! its launcher on record (under the row's ordinary team rules, which the
//! session scope middleware enforced); for a session with no row, the user its
//! records are bound to. Every other caller, and a session that does not exist,
//! gets `404`, never told apart; no credential is `401` (the tenant
//! middleware's).

use std::collections::HashMap;
use std::time::Duration;

use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    ContextBodyUnavailableReason, ContextBreakdown, ContextBreakdownErrorCode,
    LLM_PROXY_CONTEXT_WAIT_MAX_SECS, LlmProxyContextAnswer, LlmProxyContextRequests,
};
use axum::http::HeaderMap;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};

use crate::context_asks::{AskFailure, AskRequest};
use crate::error::{ContextBreakdownError, ServerError, ServerResult};
use crate::handlers::llm_proxy::authenticate_service;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The longest `requestId` accepted, in bytes.
const REQUEST_ID_MAX: usize = 256;

/// The `404` of a session that does not exist or that the caller may not read
/// (never told apart).
pub(crate) fn session_not_found() -> ServerError {
    ContextBreakdownError::new(
        ContextBreakdownErrorCode::SessionNotFound,
        "no such session, or it is not yours to read",
    )
    .into()
}

/// The error for an ask that failed.
fn failure(failure: AskFailure) -> ServerError {
    use ContextBreakdownErrorCode as Code;
    let mut error = match failure {
        AskFailure::Unreachable => ContextBreakdownError::new(
            Code::HolderUnreachable,
            "no proxy is polling for this session, so nothing can compute its breakdown",
        ),
        AskFailure::Timeout => ContextBreakdownError::new(
            Code::HolderTimeout,
            "the component holding the request did not answer in 60 seconds",
        ),
        AskFailure::TooManyRequests { retry_after_secs } => {
            let mut error = ContextBreakdownError::new(
                Code::TooManyRequests,
                format!("too many requests; try again in {retry_after_secs} seconds"),
            );
            error.retry_after_secs = Some(retry_after_secs);
            error
        }
        AskFailure::Superseded { latest_request_id } => {
            let mut error = ContextBreakdownError::new(
                Code::RequestSuperseded,
                "a newer request finished; ask again without a requestId",
            );
            error.latest_request_id = latest_request_id;
            error
        }
        AskFailure::BodyUnavailable { reason } => {
            let mut error = ContextBreakdownError::new(
                Code::BodyUnavailable,
                "the component holding the request no longer has it",
            );
            error.reason = reason;
            error
        }
        AskFailure::Unparseable => ContextBreakdownError::new(
            Code::UnparseableBody,
            "the held request is not a JSON request of a known provider dialect",
        ),
        AskFailure::HolderError => ContextBreakdownError::new(
            Code::HolderError,
            "the component holding the request answered with an error",
        ),
    };
    if error.reason.is_none() && error.code == Code::BodyUnavailable {
        error.reason = Some(ContextBodyUnavailableReason::NotCaptured);
    }
    error.into()
}

/// What a `GET .../context-breakdown` query asks.
struct Query_ {
    request_id: Option<String>,
    refresh: bool,
}

fn parse_query(query: &HashMap<String, String>) -> ServerResult<Query_> {
    let invalid = |detail: &str| -> ServerError {
        ContextBreakdownError::new(ContextBreakdownErrorCode::InvalidRequestId, detail).into()
    };
    let request_id = match query.get("requestId") {
        None => None,
        Some(id)
            if id.is_empty() || id.len() > REQUEST_ID_MAX || id.chars().any(char::is_control) =>
        {
            return Err(invalid(
                "requestId must be 1 to 256 bytes with no control character",
            ));
        }
        Some(id) => Some(id.clone()),
    };
    let refresh = match query.get("refresh").map(String::as_str) {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err(invalid("refresh must be true or false")),
    };
    Ok(Query_ {
        request_id,
        refresh,
    })
}

#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/context-breakdown",
    params(
        ("id" = String, Path, description = "The session id"),
        ("requestId" = Option<String>, Query, description = "The request the caller wants: the viewer's latest `main` usage record. Without it the holder answers for the last `main` request that completed with usage"),
        ("refresh" = Option<bool>, Query, description = "Recompute instead of answering from the per-(session, requestId) cache; at most once a minute per session")
    ),
    responses(
        (status = 200, description = "The breakdown", body = ContextBreakdown),
        (status = 400, description = "invalid_request_id: requestId is empty, over 256 bytes or has a control character, or refresh is not a boolean"),
        (status = 401, description = "unauthorized: no credential"),
        (status = 404, description = "session_not_found: no such session, or the caller may not read its records (never told apart)"),
        (status = 409, description = "request_superseded: requestId is not the request the holder keeps; the body carries latestRequestId"),
        (status = 410, description = "body_unavailable: the holder no longer has the body; reason is session_ended, evicted, too_large or not_captured"),
        (status = 422, description = "unparseable_body: the held body is not a JSON request of a known provider dialect"),
        (status = 429, description = "too_many_requests: a per-user or per-session limit, or refresh inside its minute; Retry-After names the seconds"),
        (status = 502, description = "holder_error: the holder answered with an error of its own, or an answer the hub's validation refused"),
        (status = 503, description = "holder_unreachable: no proxy is polling for this session, or the session is local-MITM and the caller reached the hub"),
        (status = 504, description = "holder_timeout: no answer in 60 seconds")
    ),
    tag = "sessions"
)]
/// `GET /api/v1/sessions/{id}/context-breakdown`: the context breakdown of the
/// session's last `main` request, computed on demand where its plaintext is.
pub async fn get_context_breakdown(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    extensions: axum::http::Extensions,
) -> ServerResult<Json<ContextBreakdown>> {
    let query = parse_query(&query)?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let user_id = extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.user_id.clone());
    let Some(access) =
        proxy_session_access(&state, &org_id, user_id.as_deref(), &session_id).await?
    else {
        return Err(session_not_found());
    };

    // Where the plaintext is: a remote proxy that posted for the session, else
    // this host's own capture.
    let outcome = match access.capture_session_id {
        Some(capture_session_id) => {
            state
                .context_asks
                .ask(AskRequest {
                    org_id,
                    ah_session_id: session_id,
                    capture_session_id,
                    owner_key: user_id.clone().unwrap_or_else(|| "anonymous".to_string()),
                    request_id: query.request_id,
                    refresh: query.refresh,
                })
                .await
        }
        _ => local_ask(&state, &session_id, query).await,
    };
    match outcome {
        Ok(breakdown) => Ok(Json((*breakdown).clone())),
        Err(error) => Err(failure(error)),
    }
}

/// What the caller may do with a session a remote proxy may serve.
pub(crate) struct ProxySessionAccess {
    /// The capture session the proxy holds the session under, when a remote
    /// proxy of the organization posted for the session and its records are
    /// the caller's to read; `None` for a session this host's own capture
    /// serves.
    pub(crate) capture_session_id: Option<String>,
    /// Whether the session has a row on this server.
    pub(crate) has_row: bool,
}

/// Whether the caller may ask the holder of `session_id`'s request bodies, or
/// act on the session it serves, and where the holder is: authorization is
/// that of the session's usage records ([`crate::proxy_usage`], LRC-AREQ1).
/// `None` means the caller may not (the routes answer `404`, never told apart
/// from a session that does not exist).
///
/// Who may: the launcher on record of a session with a hub row; for a session
/// with no row, the user its records are bound to. A single-user daemon's
/// caller carries no user id, and neither does the launcher of its sessions.
pub(crate) async fn proxy_session_access(
    state: &AppState,
    org_id: &str,
    user_id: Option<&str>,
    session_id: &str,
) -> ServerResult<Option<ProxySessionAccess>> {
    let binding = state.proxy_usage.owner_of(org_id, session_id);
    let bound_to_caller = binding.as_ref().is_some_and(|owner| owner.may_read(user_id));
    let launcher =
        crate::handlers::sessions::session_launcher_in_org(state, org_id, session_id).await?;
    let allowed = match &launcher {
        Some(Some(launcher)) => Some(launcher.as_str()) == user_id,
        Some(None) => user_id.is_none() || bound_to_caller,
        None => bound_to_caller || (binding.is_none() && user_id.is_none()),
    };
    if !allowed {
        return Ok(None);
    }
    let capture_session_id = state
        .proxy_usage
        .capture_session_of(org_id, session_id)
        .filter(|_| bound_to_caller || launcher.is_some());
    Ok(Some(ProxySessionAccess {
        capture_session_id,
        has_row: launcher.is_some(),
    }))
}

/// Ask this host's own capture process over its owner-only channel (the
/// session is not served by a remote proxy).
async fn local_ask(
    state: &AppState,
    session_id: &str,
    query: Query_,
) -> Result<std::sync::Arc<ContextBreakdown>, AskFailure> {
    use ah_context_channel::{LocalAsk, LocalAskError, ask, socket_path};
    let path = socket_path(session_id);
    // No channel on this host: nothing here holds the session's request.
    if !path.exists() {
        return Err(AskFailure::Unreachable);
    }
    let _admission = state.context_asks.local_admit(session_id, query.refresh)?;
    let requested = query.request_id.clone();
    let answer = ask(
        &path,
        &LocalAsk {
            ah_session_id: session_id.to_string(),
            request_id: query.request_id,
            refresh: query.refresh,
        },
        crate::context_asks::ASK_TIMEOUT,
    )
    .await
    .map_err(|error| match error {
        LocalAskError::Timeout => AskFailure::Timeout,
        LocalAskError::Unreachable(_) => AskFailure::Unreachable,
        LocalAskError::Malformed(_) => AskFailure::HolderError,
    })?;
    crate::context_asks::outcome_of_answer(session_id, requested.as_deref(), answer)
}

#[utoipa::path(
    get,
    path = "/api/v1/llm-proxy/context-requests",
    params(("wait" = Option<u64>, Query, description = "Seconds to hold the poll when no ask is waiting, 0 to 30")),
    responses(
        (status = 200, description = "At most 8 asks for sessions the proxy's organization owns; empty when the wait elapsed with none", body = LlmProxyContextRequests),
        (status = 400, description = "wait is not a whole number of seconds from 0 to 30"),
        (status = 401, description = "Not an active proxy service token"),
        (status = 403, description = "The service token lacks the llm-usage:write scope")
    ),
    tag = "llm-proxy"
)]
/// `GET /api/v1/llm-proxy/context-requests[?wait=<seconds, 0..30>]`: a proxy
/// polls for the asks of the sessions it serves.
pub async fn get_context_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> ServerResult<Json<LlmProxyContextRequests>> {
    let caller = authenticate_service(&state, &headers).await?;
    require_usage_scope(&caller.scopes)?;
    let wait = match query.get("wait") {
        None => 0,
        Some(text) => text
            .parse::<u64>()
            .ok()
            .filter(|wait| *wait <= LLM_PROXY_CONTEXT_WAIT_MAX_SECS)
            .ok_or_else(|| {
                ServerError::BadRequest(format!(
                    "wait must be a whole number of seconds from 0 to {LLM_PROXY_CONTEXT_WAIT_MAX_SECS}"
                ))
            })?,
    };
    let requests = state.context_asks.poll(&caller.org_id, Duration::from_secs(wait)).await;
    Ok(Json(LlmProxyContextRequests { requests }))
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/context-requests/{id}",
    params(("id" = String, Path, description = "The ask's id")),
    request_body = LlmProxyContextAnswer,
    responses(
        (status = 200, description = "The answer was handed to the waiting caller"),
        (status = 400, description = "Malformed body"),
        (status = 401, description = "Not an active proxy service token"),
        (status = 403, description = "The service token lacks the llm-usage:write scope"),
        (status = 404, description = "The ask is unknown, expired, answered, or another organization's"),
        (status = 413, description = "The answer is over 256 KiB")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/context-requests/{id}`: a proxy answers an ask.
pub async fn post_context_answer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(answer): Json<LlmProxyContextAnswer>,
) -> ServerResult<axum::http::StatusCode> {
    let caller = authenticate_service(&state, &headers).await?;
    require_usage_scope(&caller.scopes)?;
    match state.context_asks.answer(&caller.org_id, &id, answer) {
        Some(()) => Ok(axum::http::StatusCode::OK),
        // Unknown, expired, answered, or another organization's: alike.
        None => Err(ServerError::NotFound(
            "no such context breakdown ask".to_string(),
        )),
    }
}

fn require_usage_scope(scopes: &[String]) -> ServerResult<()> {
    if scopes.iter().any(|scope| scope == ah_local_db::LLM_USAGE_WRITE_SCOPE) {
        Ok(())
    } else {
        Err(ServerError::Forbidden(format!(
            "the proxy service token lacks the {} scope",
            ah_local_db::LLM_USAGE_WRITE_SCOPE
        )))
    }
}
