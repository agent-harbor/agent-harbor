// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator-initiated account switch's routes
//! (`specs/REST-Service/API.md` § Switch Session Account;
//! `specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated switch
//! and ASTR-AREQ1; milestone M7 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`):
//!
//! - `POST /api/v1/sessions/{id}/account-switch` ([`post_account_switch`]):
//!   the operator's switch, with a `target_account` or a `strategy`;
//! - `GET /api/v1/llm-proxy/switch-requests[?wait=]` ([`get_switch_requests`])
//!   and `POST /api/v1/llm-proxy/switch-requests/{id}`
//!   ([`post_switch_answer`]): the proxy's poll and answer (service token with
//!   `llm-usage:write`).
//!
//! The switch is performed **where the binding is**: this server only
//! authorizes, validates the request and forwards. For a session a remote
//! proxy serves, the hub queues the switch for that proxy
//! ([`crate::account_switch_asks`]), which re-binds the capture session for
//! the session's next request, and the hub records it as the session event
//! `SessionAccountSwitched` (reason `operator`). A session this host's own
//! capture serves (local MITM) has no remote proxy to forward to, and the hub
//! cannot tell it from a remote one it has no usage records for
//! (`issues/2026-11-14-usage-summary-holder-unreachable-has-no-hub-side-local-
//! mitm-signal.org`): it answers `503 holder_unreachable`.
//!
//! **Authorization** is that of the session's usage records, as for the
//! context breakdown ([`super::context_breakdown::proxy_session_access`]):
//! the session scope middleware admits the caller to a session with a row
//! under its ordinary rules, the proxy's binding is then pinned to the
//! session's launcher. Every other caller, another tenant's included, and a
//! session that does not exist get `404`; no credential is `401` (the
//! authentication layer).

use std::collections::HashMap;
use std::time::Duration;

use ah_domain_types::{AccountLineageReason, AccountStrategy};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    AccountSwitchRefusal, AccountSwitchRefusalReason, AccountSwitchRequest, AccountSwitchResponse,
    LLM_PROXY_CONTEXT_WAIT_MAX_SECS, LlmProxySwitchAnswer, LlmProxySwitchRequests,
    LlmProxySwitched, SessionEvent, UnknownStrategyBody,
};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
};

use crate::account_switch_asks::{SwitchAsk, SwitchFailure};
use crate::error::{ServerError, ServerResult};
use crate::handlers::context_breakdown::proxy_session_access;
use crate::handlers::llm_proxy::authenticate_service;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The largest body of a switch request: two short names.
const BODY_MAX: usize = 4096;

fn json(status: StatusCode, body: &impl serde::Serialize) -> Response {
    (status, Json(body)).into_response()
}

/// A `{"error", "message"}` answer.
fn problem(status: StatusCode, error: &str, message: impl Into<String>) -> Response {
    json(
        status,
        &serde_json::json!({ "error": error, "message": message.into() }),
    )
}

/// The `400` of a request the hub refuses before asking anyone.
fn bad_request(error: &str, message: impl Into<String>) -> Response {
    json(
        StatusCode::BAD_REQUEST,
        &UnknownStrategyBody {
            error: error.to_string(),
            message: message.into(),
            strategies: served_strategies(),
        },
    )
}

fn served_strategies() -> Vec<String> {
    AccountStrategy::served_names().into_iter().map(str::to_string).collect()
}

/// What the request asks, validated.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SwitchChoice {
    /// Move to this account.
    Account(String),
    /// Let this strategy choose.
    Strategy(AccountStrategy),
}

/// Read and validate the body of a switch: a `target_account` or a
/// `strategy`, never both; neither means `balanced`, and `auto` is `balanced`
/// ([`AccountStrategy::parse`]). The `Err` is the answer to send (boxed: a
/// response is large for an error variant).
pub(crate) fn parse_choice(body: &[u8]) -> Result<SwitchChoice, Box<Response>> {
    if body.len() > BODY_MAX {
        return Err(Box::new(problem(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "the account switch body is at most 4 KiB",
        )));
    }
    // No body at all is the default switch, as `{}` is.
    let request: AccountSwitchRequest = if body.iter().all(u8::is_ascii_whitespace) {
        AccountSwitchRequest::default()
    } else {
        serde_json::from_slice(body).map_err(|_| {
            Box::new(bad_request(
                "invalid_request",
                "the body is a JSON object with an optional `target_account` and an optional \
                 `strategy`",
            ))
        })?
    };
    match (request.target_account, request.strategy) {
        (Some(_), Some(_)) => Err(Box::new(bad_request(
            "target_and_strategy",
            "name an account (`target_account`) or a strategy (`strategy`), not both",
        ))),
        (Some(account), None) => {
            // The proxy host resolves the bare name; an `<agent>:<name>` label
            // is the usual mistake and is refused with the form it takes.
            if ah_credentials::validation::validate_account_name(&account).is_err() {
                return Err(Box::new(bad_request(
                    "invalid_request",
                    "`target_account` is an account name: 1-64 letters and digits, with single \
                     `-` or `_` between them, with no `<agent>:` prefix",
                )));
            }
            Ok(SwitchChoice::Account(account))
        }
        (None, Some(name)) => {
            AccountStrategy::parse(&name).map(SwitchChoice::Strategy).map_err(|unknown| {
                // The name is the caller's bytes: bounded before it is echoed.
                let shown: String = unknown.name.chars().take(64).collect();
                Box::new(bad_request(
                    "unknown_strategy",
                    format!(
                        "unknown strategy {shown:?}; the proxy host serves the strategies listed"
                    ),
                ))
            })
        }
        (None, None) => Ok(SwitchChoice::Strategy(AccountStrategy::Balanced)),
    }
}

/// The answer to a failed switch.
fn failure(failure: SwitchFailure) -> Response {
    match failure {
        SwitchFailure::Refused(reason) => json(
            StatusCode::CONFLICT,
            &AccountSwitchRefusal {
                reason,
                message: match reason {
                    AccountSwitchRefusalReason::Pinned => {
                        "the session was launched with a named account (--account), which is \
                         never switched"
                    }
                    AccountSwitchRefusalReason::NoAlternate => {
                        "the session's policy permits no other account that is not limited"
                    }
                    AccountSwitchRefusalReason::TargetNotPermitted => {
                        "that account cannot be the session's: the policy does not permit it, it \
                         is limited or unhealthy, the proxy host does not hold it, or it is the \
                         session's own"
                    }
                }
                .to_string(),
            },
        ),
        SwitchFailure::UnknownStrategy(names) => json(
            StatusCode::BAD_REQUEST,
            &UnknownStrategyBody {
                error: "unknown_strategy".to_string(),
                message: "the proxy host does not serve that strategy".to_string(),
                strategies: if names.is_empty() {
                    served_strategies()
                } else {
                    names
                },
            },
        ),
        SwitchFailure::Unreachable => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "holder_unreachable",
            "no proxy is polling for this session, so nothing can switch its account",
        ),
        SwitchFailure::SessionUnknown => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "holder_unreachable",
            "the proxy no longer holds this session's capture session (it ended, or the proxy \
             restarted and the session has not sent a request since)",
        ),
        SwitchFailure::Timeout => problem(
            StatusCode::GATEWAY_TIMEOUT,
            "holder_timeout",
            "the proxy did not answer in 60 seconds",
        ),
        SwitchFailure::TooManyRequests => {
            let mut response = problem(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "another switch of this session is in progress, or there are too many; try \
                 again in a second",
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
            response
        }
        SwitchFailure::HolderError => problem(
            StatusCode::BAD_GATEWAY,
            "holder_error",
            "the proxy answered with an error of its own",
        ),
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/account-switch",
    params(("id" = String, Path, description = "The session id")),
    request_body = AccountSwitchRequest,
    responses(
        (status = 200, description = "The session's next request uses `account`; `strategy` names the strategy of an automatic choice (`auto` is answered as `balanced`)", body = AccountSwitchResponse),
        (status = 400, description = "`unknown_strategy` (the body lists the strategy names the proxy host serves: `balanced`, `highest-limit`, `round-robin`), `target_and_strategy` (both were given), or `invalid_request`", body = UnknownStrategyBody),
        (status = 401, description = "No credential"),
        (status = 404, description = "No such session, or the caller may not act on it (never told apart)"),
        (status = 409, description = "`pinned` (launched with a named account), `no_alternate` or `target_not_permitted`", body = AccountSwitchRefusal),
        (status = 429, description = "Another switch of the session is in progress, or too many; Retry-After names the seconds"),
        (status = 502, description = "holder_error: the proxy answered with an error of its own, or an answer the hub's validation refused"),
        (status = 503, description = "holder_unreachable: no proxy is polling for this session, or the session is local-MITM and the caller reached the hub"),
        (status = 504, description = "holder_timeout: no answer in 60 seconds")
    ),
    tag = "sessions"
)]
/// `POST /api/v1/sessions/{id}/account-switch`: move the session's LLM account
/// now, to a named account or to the one a strategy chooses, for its next
/// request.
pub async fn post_account_switch(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    extensions: axum::http::Extensions,
    body: Bytes,
) -> ServerResult<Response> {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let user_id = extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.user_id.clone());
    // Authorization comes before anything about the request is said, so a
    // caller who may not act on the session learns nothing of it.
    let Some(access) =
        proxy_session_access(&state, &org_id, user_id.as_deref(), &session_id).await?
    else {
        return Err(ServerError::NotFound(
            "no such session, or it is not yours to switch".to_string(),
        ));
    };
    let choice = match parse_choice(&body) {
        Ok(choice) => choice,
        Err(response) => return Ok(*response),
    };
    let Some(capture_session_id) = access.capture_session_id else {
        // Not a session a remote proxy of this organization serves (a
        // local-MITM session, or one no proxy has announced): nothing here
        // can switch it.
        return Ok(failure(SwitchFailure::Unreachable));
    };
    let (target_account, strategy) = match &choice {
        SwitchChoice::Account(account) => (Some(account.clone()), None),
        SwitchChoice::Strategy(strategy) => (None, Some(*strategy)),
    };
    let outcome = state
        .account_switches
        .ask(SwitchAsk {
            org_id,
            ah_session_id: session_id.clone(),
            capture_session_id,
            owner_key: user_id.unwrap_or_else(|| "anonymous".to_string()),
            target_account,
            strategy: strategy.map(|strategy| strategy.name().to_string()),
        })
        .await;
    let switched = match outcome {
        Ok(switched) => switched,
        Err(error) => return Ok(failure(error)),
    };
    if access.has_row {
        record_switch(
            &state,
            &tenant_ctx,
            &session_id,
            &switched,
            AccountLineageReason::Operator,
        )
        .await;
    }
    Ok(json(
        StatusCode::OK,
        &AccountSwitchResponse {
            previous_account: switched.previous_account,
            account: switched.account,
            strategy: strategy.map(|strategy| strategy.name().to_string()),
        },
    ))
}

/// Switch `session_id` of `org` at once for an Extension whose grant covers
/// it (`specs/Intents.md` § Switch a session's account, "From `extension`
/// with the grant"; `crate::plugin_intents::IntentLine::SwitchAccount`): to
/// `account` when given, the default strategy otherwise. The grant is the
/// authorization; the switch is performed where the binding is, as the
/// operator's is ([`post_account_switch`]), and recorded the same way. The
/// `Err` is the reason the Extension is told.
pub(crate) async fn switch_granted(
    state: &AppState,
    org: &str,
    session_id: &str,
    account: Option<String>,
) -> Result<(), String> {
    switch_on_behalf(
        state,
        org,
        session_id,
        account,
        AccountLineageReason::Operator,
    )
    .await
    .map(|_| ())
    .map_err(|refusal| refusal.to_string())
}

/// Why [`switch_on_behalf`] did not switch a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OnBehalfRefusal {
    /// `account` is not an account name.
    InvalidAccount(String),
    /// No remote proxy of the organization serves the session: a local-MITM
    /// session, or one no proxy has announced yet (`holder_unreachable`).
    NoHolder,
    /// The session's row cannot be read.
    SessionUnreadable(String),
    /// The session's proxy did not switch it.
    Failed(SwitchFailure),
}

impl std::fmt::Display for OnBehalfRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidAccount(account) => write!(f, "`{account}` is not an account name"),
            Self::NoHolder => f.write_str(
                "no remote proxy of the organization serves the session, so it cannot be \
                 switched (holder_unreachable)",
            ),
            Self::SessionUnreadable(error) => write!(f, "the session cannot be read: {error}"),
            Self::Failed(failure) => {
                write!(f, "the session's proxy did not switch it: {failure:?}")
            }
        }
    }
}

/// Switch `session_id` of `org` at once on behalf of a caller the server
/// already authorized (an Extension's grant, or credential rotation after an
/// expired login, `specs/Session-Activity-States.md` § An expired login): to
/// `account` when given, the default strategy otherwise, performed where the
/// binding is and recorded with `reason`. The `Ok` is the proxy's answer.
pub(crate) async fn switch_on_behalf(
    state: &AppState,
    org: &str,
    session_id: &str,
    account: Option<String>,
    reason: AccountLineageReason,
) -> Result<LlmProxySwitched, OnBehalfRefusal> {
    if let Some(account) = &account {
        if ah_credentials::validation::validate_account_name(account).is_err() {
            return Err(OnBehalfRefusal::InvalidAccount(account.clone()));
        }
    }
    let Some(capture_session_id) = state.proxy_usage.capture_session_of(org, session_id) else {
        return Err(OnBehalfRefusal::NoHolder);
    };
    let launcher = crate::handlers::sessions::session_launcher_in_org(state, org, session_id)
        .await
        .map_err(|error| OnBehalfRefusal::SessionUnreadable(error.to_string()))?;
    let strategy = account.is_none().then(|| AccountStrategy::Balanced.name().to_string());
    let switched = state
        .account_switches
        .ask(SwitchAsk {
            org_id: org.to_string(),
            ah_session_id: session_id.to_string(),
            capture_session_id,
            owner_key: launcher.clone().flatten().unwrap_or_else(|| "extension".to_string()),
            target_account: account,
            strategy,
        })
        .await
        .map_err(OnBehalfRefusal::Failed)?;
    if launcher.is_some() {
        match ah_local_db::TenantId::new(org).map(TenantContext::new) {
            Ok(tenant) => record_switch(state, &tenant, session_id, &switched, reason).await,
            Err(error) => {
                tracing::warn!(session_id, %error, "the switch was not recorded: the organization id is not valid");
            }
        }
    }
    Ok(switched)
}

/// Record the switch the proxy performed: the session's durable account
/// affinity and the session event `SessionAccountSwitched` with `reason`
/// (`operator` for a person's or an Extension's switch, `auth_failure` for
/// credential rotation). The switch is already done, so a record that fails
/// is logged, never an error to the caller: the proxy's binding is what
/// serves the session's next request.
async fn record_switch(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    switched: &LlmProxySwitched,
    reason: AccountLineageReason,
) {
    let at = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
    if let Err(error) = ah_local_db::SessionStore::new(state.db.pool(), tenant)
        .record_account_switch(
            session_id,
            &switched.account,
            switched.provider.as_deref(),
            reason,
            at,
        )
        .await
    {
        tracing::warn!(session_id, %error, "the account switch was not recorded on the session");
    }
    let event = SessionEvent::session_account_switched(
        Some(&switched.previous_account),
        switched.account.clone(),
        switched.provider.as_deref(),
        reason,
        at,
    );
    if let Err(error) = state.session_store.add_session_event(session_id, event).await {
        tracing::warn!(session_id, %error, "the account switch event was not recorded");
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/llm-proxy/switch-requests",
    params(("wait" = Option<u64>, Query, description = "Seconds to hold the poll when no switch is waiting, 0 to 30")),
    responses(
        (status = 200, description = "At most 8 switches for sessions the proxy's organization owns; empty when the wait elapsed with none", body = LlmProxySwitchRequests),
        (status = 400, description = "wait is not a whole number of seconds from 0 to 30"),
        (status = 401, description = "Not an active proxy service token"),
        (status = 403, description = "The service token lacks the llm-usage:write scope")
    ),
    tag = "llm-proxy"
)]
/// `GET /api/v1/llm-proxy/switch-requests[?wait=<seconds, 0..30>]`: a proxy
/// polls for the operator's switches of the sessions it serves.
pub async fn get_switch_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> ServerResult<Json<LlmProxySwitchRequests>> {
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
    let requests = state.account_switches.poll(&caller.org_id, Duration::from_secs(wait)).await;
    Ok(Json(LlmProxySwitchRequests { requests }))
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/switch-requests/{id}",
    params(("id" = String, Path, description = "The switch's id")),
    request_body = LlmProxySwitchAnswer,
    responses(
        (status = 200, description = "The answer was handed to the waiting caller"),
        (status = 400, description = "Malformed body"),
        (status = 401, description = "Not an active proxy service token"),
        (status = 403, description = "The service token lacks the llm-usage:write scope"),
        (status = 404, description = "The switch is unknown, expired, answered, or another organization's")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/switch-requests/{id}`: a proxy answers a switch.
pub async fn post_switch_answer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(answer): Json<LlmProxySwitchAnswer>,
) -> ServerResult<StatusCode> {
    let caller = authenticate_service(&state, &headers).await?;
    require_usage_scope(&caller.scopes)?;
    match state.account_switches.answer(&caller.org_id, &id, answer) {
        Some(()) => Ok(StatusCode::OK),
        // Unknown, expired, answered, or another organization's: alike.
        None => Err(ServerError::NotFound("no such account switch".to_string())),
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

#[cfg(test)]
mod tests {
    //! The body rules of a switch, as the spec states them. Pure: no server.

    use super::*;

    fn refused(body: &str) -> (StatusCode, serde_json::Value) {
        let response = *parse_choice(body.as_bytes()).expect_err("the body is refused");
        let status = response.status();
        let bytes =
            futures::executor::block_on(axum::body::to_bytes(response.into_body(), 1 << 16))
                .expect("body");
        (status, serde_json::from_slice(&bytes).expect("json"))
    }

    #[test]
    fn neither_key_is_balanced_and_auto_is_its_alias() {
        for body in [
            "",
            "  ",
            "{}",
            r#"{"strategy":"balanced"}"#,
            r#"{"strategy":"auto"}"#,
            r#"{"strategy":" AUTO "}"#,
        ] {
            assert_eq!(
                parse_choice(body.as_bytes()).expect("a choice"),
                SwitchChoice::Strategy(AccountStrategy::Balanced),
                "{body:?}"
            );
        }
        assert_eq!(
            parse_choice(br#"{"strategy":"highest-limit"}"#).expect("a choice"),
            SwitchChoice::Strategy(AccountStrategy::HighestLimit)
        );
        assert_eq!(
            parse_choice(br#"{"strategy":"round-robin"}"#).expect("a choice"),
            SwitchChoice::Strategy(AccountStrategy::RoundRobin)
        );
        assert_eq!(
            parse_choice(br#"{"target_account":"work-2"}"#).expect("a choice"),
            SwitchChoice::Account("work-2".to_string())
        );
    }

    #[test]
    fn both_keys_and_an_unknown_strategy_are_400_and_list_the_served_names() {
        let served = serde_json::json!(["balanced", "highest-limit", "round-robin"]);
        let (status, body) = refused(r#"{"target_account":"work","strategy":"balanced"}"#);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "target_and_strategy");
        assert_eq!(body["strategies"], served);
        let (status, body) = refused(r#"{"strategy":"cheapest"}"#);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "unknown_strategy");
        assert_eq!(body["strategies"], served);
        assert!(body["message"].as_str().is_some_and(|m| m.contains("cheapest")));
        // `default` is a device's prompting rule, not a served strategy.
        assert_eq!(
            refused(r#"{"strategy":"default"}"#).1["error"],
            "unknown_strategy"
        );
    }

    #[test]
    fn malformed_bodies_labels_and_oversized_bodies_are_refused() {
        for body in [
            "not json",
            r#"{"targetAccount":"work"}"#,
            r#"{"target_account":"claude:work"}"#,
            r#"{"target_account":""}"#,
            r#"{"target_account":"../x"}"#,
            r#"{"strategy":7}"#,
        ] {
            let (status, answer) = refused(body);
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(answer["error"], "invalid_request", "{body}");
        }
        let long = format!(r#"{{"strategy":"{}"}}"#, "x".repeat(BODY_MAX));
        assert_eq!(refused(&long).0, StatusCode::PAYLOAD_TOO_LARGE);
        // A long unknown name is bounded when echoed.
        let (_, answer) = refused(&format!(r#"{{"strategy":"{}"}}"#, "y".repeat(1000)));
        assert!(answer["message"].as_str().is_some_and(|message| message.len() < 300));
    }
}
