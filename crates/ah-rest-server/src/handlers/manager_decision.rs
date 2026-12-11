// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/manager-decision`: the decision a Manager's
//! scheduler on another server made about one of this server's sessions
//! (`specs/REST-Service/API.md` § Deliver a Manager decision;
//! `specs/Manager-Agent.md` § The evaluation scheduler, "Sessions on other
//! servers", "Only the decision crosses the substrate").
//!
//! This server is the session's owner and the authority over its wait and
//! its consent. It never runs the Manager: it checks, in order, that it did
//! not deliver this operation already (a retry is answered as it was) and
//! did not answer the item already, under any operation id or claimant
//! ([`crate::inbox_claims::DeliveredDecisions`]), that the
//! claim on the item is held by the sending claimant, that the session still
//! waits on the item, and that the session's own stored `manager` block
//! permits the action, and then delivers the decision as its own scheduler
//! would ([`crate::session_delivery::deliver_manager_decision`]). A direct
//! session is delivered by its origin: the decision is relayed down the
//! origin's reverse stream (`managerDecision`), and the origin makes the same
//! checks itself ([`manager_decision_here`], which never relays).

use ah_local_db::{TeamContext, TenantContext};
use ah_manager_agent::decision::{
    AssembledPrompt, ConsentDecision, DeadlineStep, DecisionOutcome, DecisionPoint, ManagerAction,
    ManagerActionKind, QuestionGate, deadline_step,
};
use ah_rest_api_contract::{
    FilterQuery, InboxItemKind, MANAGER_DECISION_CLAIM_NOT_HELD, MANAGER_DECISION_HELD_ON_QUESTION,
    MANAGER_DECISION_NO_LONGER_WAITING, MANAGER_DECISION_NOT_CONSENTED, ManagerDecisionAction,
    ManagerDecisionActionKind, ManagerDecisionDelivery, ManagerDecisionDeliveryResponse,
    ManagerDecisionOutcome, ManagerDecisionRefusal,
};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};

use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::inbox_claims::{DecisionBegun, DecisionFor};
use crate::state::AppState;

#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/manager-decision",
    params(("id" = String, Path, description = "The session the decision is about")),
    request_body = ManagerDecisionDelivery,
    responses(
        (status = 200, description = "Delivered, or deferred because the session's own consent does not permit it", body = ManagerDecisionDeliveryResponse),
        (status = 400, description = "A body without itemId, kind, action or claimant, or a malformed operation id"),
        (status = 403, description = "An agent's credential (session capability token, SDK token) or a person's UI credential"),
        (status = 404, description = "No session the caller can see"),
        (status = 409, description = "claim_not_held, or no_longer_waiting (the wait ended, or this server already answered the item): nothing was delivered; a plain conflict for an operation id in delivery or reused for another item, or another delivery to the item in progress", body = ManagerDecisionRefusal),
        (status = 503, description = "A direct session's origin is unreachable or did not answer (origin_unreachable, origin_no_answer)")
    ),
    tag = "sessions"
)]
/// Deliver a Manager decision made on another server
/// (`specs/REST-Service/API.md` § Deliver a Manager decision).
pub async fn deliver_manager_decision(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ManagerDecisionDelivery>, axum::extract::rejection::JsonRejection>,
) -> Response {
    // "Who may call": only a server acting as a Manager's scheduler, with its
    // fleet connection's credential. An agent's credentials and a page's are
    // refused, whatever the claim (the data-access layer already refuses a
    // session token on this route; this holds whatever layer runs first).
    if let Some(refused) = refused_caller(&headers) {
        return ServerError::Forbidden(refused.to_string()).into_response();
    }
    let request = match admit(body) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    if let Err(error) =
        crate::handlers::sessions::require_tenant_session(&state, &tenant_ctx, &session_id).await
    {
        return error.into_response();
    }
    match crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await {
        Ok(Some(direct)) => {
            relay_to_origin(
                &state,
                &tenant_ctx,
                &direct.origin_device_id,
                &session_id,
                request,
            )
            .await
        }
        Ok(None) => deliver_here(&state, &tenant_ctx, &team_ctx, &session_id, request).await,
        Err(error) => error.into_response(),
    }
}

/// Answer a Manager decision for a session this server runs, never relaying
/// it: what a daemon calls for the `managerDecision` request its reverse
/// stream carries (`specs/REST-Service/API.md`, daemon-channel kind
/// `managerDecision`). The origin trusts the stream and the relayed
/// claimant, and makes the claim, wait and consent checks here. Not
/// relaying is what keeps a relayed decision from being relayed again,
/// whatever this server's own direct-session table holds.
pub async fn manager_decision_here(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &TeamContext,
    session_id: &str,
    request: ManagerDecisionDelivery,
) -> Response {
    let request = match admit(Ok(Json(request))) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    if let Err(error) =
        crate::handlers::sessions::require_tenant_session(state, tenant_ctx, session_id).await
    {
        return error.into_response();
    }
    deliver_here(state, tenant_ctx, team_ctx, session_id, request).await
}

/// Why a caller presenting these headers may not deliver a decision, if it
/// may not: an agent's credential (a session capability token or an SDK
/// token) or a person's UI credential (`AhUiToken`, the WebUI's cookie).
pub(crate) fn refused_caller(headers: &HeaderMap) -> Option<&'static str> {
    if crate::data_auth::presents_agent_credential(headers) {
        return Some("an agent session's credential cannot deliver a Manager decision");
    }
    if crate::data_auth::presents_ui_credential(headers) {
        return Some(
            "a person's UI credential cannot deliver a Manager decision: a page does not act as a \
             Manager's scheduler",
        );
    }
    None
}

/// The body's checks: an item, a claimant and a well-formed operation id,
/// trimmed. A body axum cannot read is a `400`, as every invalid request
/// here.
fn admit(
    body: Result<Json<ManagerDecisionDelivery>, axum::extract::rejection::JsonRejection>,
) -> Result<ManagerDecisionDelivery, ServerError> {
    let Json(mut request) =
        body.map_err(|rejection| ServerError::BadRequest(rejection.body_text()))?;
    request.item_id = request.item_id.trim().to_string();
    request.claimant = request.claimant.trim().to_string();
    if request.item_id.is_empty() {
        return Err(ServerError::BadRequest(
            "a decision names its item (itemId)".into(),
        ));
    }
    if request.claimant.is_empty() {
        return Err(ServerError::BadRequest(
            "a decision names the claimant its claim was taken under".into(),
        ));
    }
    if let Some(operation_id) = request.operation_id.as_deref() {
        crate::handlers::sessions::validate_delivery_operation_id(operation_id)?;
    }
    Ok(request)
}

/// Relay `request` to the direct session's origin and answer what it
/// answers (`specs/REST-Service/API.md` § Deliver a Manager decision, "A
/// direct session"). The request always carries an operation id, so a `503`
/// names the delivery a retry must repeat.
async fn relay_to_origin(
    state: &AppState,
    tenant_ctx: &TenantContext,
    origin_device_id: &str,
    session_id: &str,
    mut request: ManagerDecisionDelivery,
) -> Response {
    let operation_id = request.operation_id.get_or_insert_with(new_operation_id).clone();
    let answer = state
        .daemon_channels
        .request_manager_decision(
            tenant_ctx.org_id().as_str(),
            origin_device_id,
            session_id,
            request,
        )
        .await;
    match answer {
        Ok(answer) => (
            StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(answer.body),
        )
            .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "code": crate::handlers::direct_sessions::origin_error_code(&error),
                "message": error.to_string(),
                "operationId": operation_id,
            })),
        )
            .into_response(),
    }
}

fn new_operation_id() -> String {
    format!("sdo-{}", uuid::Uuid::new_v4().simple())
}

/// A `409` refusal: nothing was delivered.
fn refusal(
    code: &str,
    message: String,
    claim: Option<ah_rest_api_contract::InboxClaim>,
) -> Response {
    (
        StatusCode::CONFLICT,
        Json(ManagerDecisionRefusal {
            code: code.to_string(),
            message: Some(message),
            claim,
        }),
    )
        .into_response()
}

/// The owner's checks and the delivery (module docs), for a session this
/// server runs.
async fn deliver_here(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &TeamContext,
    session_id: &str,
    request: ManagerDecisionDelivery,
) -> Response {
    let operation_id = request.operation_id.clone().unwrap_or_else(new_operation_id);
    let decision = DecisionFor {
        session_id,
        operation_id: &operation_id,
        item_id: &request.item_id,
        request_id: request.request_id.as_deref(),
        claimant: &request.claimant,
    };
    // At most once per operation id: a retry of a delivered decision is
    // answered as it was, and delivers nothing more. An item this server
    // already answered is not answered again, whoever sends the decision
    // under whichever id: a native question stays listed, its claim
    // released, until the recorder reports the session resumed.
    let ledger = state.config.inbox_claims.decisions();
    match ledger.begin(&decision) {
        DecisionBegun::Fresh => {}
        DecisionBegun::Delivered(answer) => return Json(answer).into_response(),
        DecisionBegun::Answered => {
            return refusal(
                MANAGER_DECISION_NO_LONGER_WAITING,
                format!(
                    "{} was answered already: this server delivered a decision for it",
                    request.item_id
                ),
                None,
            );
        }
        DecisionBegun::InFlight => {
            return ServerError::Conflict(format!(
                "the delivery {operation_id} is being carried out; retry it once it ends"
            ))
            .into_response();
        }
        DecisionBegun::ItemInFlight => {
            return ServerError::Conflict(format!(
                "a decision for {} is being delivered; retry once it ends",
                request.item_id
            ))
            .into_response();
        }
        DecisionBegun::Reused => {
            return ServerError::Conflict(format!(
                "the operation id {operation_id} was used for another delivery"
            ))
            .into_response();
        }
    }
    let answer = checked_delivery(
        state,
        tenant_ctx,
        team_ctx,
        session_id,
        &request,
        &operation_id,
    )
    .await;
    match &answer {
        Ok(Checked::Delivered(delivered)) => ledger.delivered(&decision, delivered.clone()),
        Ok(Checked::NotWaiting { listed: false, .. }) => {
            // The item is no longer listed: its answered record goes too.
            ledger.abandon(&decision);
            ledger.forget_item(&request.item_id);
        }
        _ => ledger.abandon(&decision),
    }
    match answer {
        Ok(Checked::Delivered(delivered) | Checked::Deferred(delivered)) => {
            Json(delivered).into_response()
        }
        Ok(Checked::Refused(response) | Checked::NotWaiting { response, .. }) => response,
        Err(error) => error.into_response(),
    }
}

/// What the checks and the delivery came to.
enum Checked {
    Delivered(ManagerDecisionDeliveryResponse),
    Deferred(ManagerDecisionDeliveryResponse),
    /// A `409` refusal: `claim_not_held`.
    Refused(Response),
    /// A `409` refusal: `no_longer_waiting`. `listed` says whether the
    /// inbox still lists an item of that id (as another kind or request):
    /// only an item no longer listed loses its answered record, so a
    /// decision naming the wrong wait cannot clear the record that keeps the
    /// listed one from being answered twice.
    NotWaiting {
        response: Response,
        listed: bool,
    },
}

async fn checked_delivery(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &TeamContext,
    session_id: &str,
    request: &ManagerDecisionDelivery,
    operation_id: &str,
) -> Result<Checked, ServerError> {
    let answer = |outcome, reason: Option<&str>| ManagerDecisionDeliveryResponse {
        session_id: session_id.to_string(),
        item_id: request.item_id.clone(),
        operation_id: operation_id.to_string(),
        outcome,
        reason: reason.map(str::to_string),
    };
    // 1. The claim is held by the sender, on this server's clock.
    let now_ms =
        u64::try_from(state.cache_warmth.clock().now().timestamp_millis()).unwrap_or_default();
    let claim = state.config.inbox_claims.holder(&request.item_id, now_ms);
    if claim.as_ref().is_none_or(|claim| claim.claimant != request.claimant) {
        return Ok(Checked::Refused(refusal(
            MANAGER_DECISION_CLAIM_NOT_HELD,
            format!(
                "the claim on {} is not held by {}",
                request.item_id, request.claimant
            ),
            claim.as_ref().map(crate::handlers::inbox::claim_body),
        )));
    }
    // 2. The session still waits on the item: the same id, kind and request,
    // and a status that does not end the wait, as the caller's inbox lists it.
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    let inbox = crate::inbox::inbox_for(
        state,
        &FilterQuery::default(),
        &org_id,
        team,
        allow_unscoped,
    )
    .await
    .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))?;
    let item_listed = inbox.items.iter().any(|listed| listed.id == request.item_id);
    let Some(listed) = inbox.items.into_iter().find(|listed| {
        // An item no session raised (a note) is never a session's decision.
        let Some(session) = &listed.session else {
            return false;
        };
        listed.id == request.item_id
            && session.id == session_id
            && listed.kind == request.kind
            && listed.request_id == request.request_id
            && !crate::inbox::status_ends_wait(
                crate::inbox::inbox_kind(listed.kind),
                &session.status,
            )
    }) else {
        return Ok(Checked::NotWaiting {
            response: refusal(
                MANAGER_DECISION_NO_LONGER_WAITING,
                format!(
                    "session {session_id} no longer waits on {} as the decision was made for",
                    request.item_id
                ),
                None,
            ),
            listed: item_listed,
        });
    };
    // 3. The session's own stored consent permits the action: the caller's
    // view of the block is not trusted.
    let stored = state
        .session_store
        .get_session(session_id)
        .await
        .map_err(|error| ServerError::Internal(error.to_string()))?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    let held = matches!(
        listed.kind,
        InboxItemKind::BlockedQuestion | InboxItemKind::PermissionGate
    );
    let decision_point = match listed.kind {
        InboxItemKind::EndedTurn => DecisionPoint::turn_end(String::new(), Vec::new()),
        InboxItemKind::BlockedQuestion | InboxItemKind::PermissionGate => {
            let Some(request_id) = listed.request_id.clone() else {
                return Err(ServerError::BadRequest(
                    "the park names no request a decision could answer".into(),
                ));
            };
            let gate = match listed.kind {
                InboxItemKind::BlockedQuestion if listed.question.is_some() => {
                    QuestionGate::Question
                }
                _ => QuestionGate::Permission,
            };
            DecisionPoint::parked_on(
                gate,
                request_id,
                listed.question.clone().unwrap_or_default(),
                Vec::new(),
            )
        }
        InboxItemKind::LoginRequest
        | InboxItemKind::LoginExpired
        | InboxItemKind::ApprovalRequest
        | InboxItemKind::BudgetApprovalRequired
        | InboxItemKind::AsyncFeedback
        // A sudo or egress gate, an AREQ's approval and a terminal handed
        // to a person are a person's decisions, as an approval is.
        | InboxItemKind::SecurityApproval
        | InboxItemKind::AreqApproval
        | InboxItemKind::InteractiveCommand
        // Only the user confirms a call's verdict, or reviews a note.
        | InboxItemKind::CallVerdict
        | InboxItemKind::UnreviewedNote => {
            return Err(ServerError::BadRequest(
                "the item is not a decision for the Manager".into(),
            ));
        }
    };
    let action = manager_action(&request.action);
    // The race guard of the scheduler's own consent check (B34): a session
    // with no `--auto-answer` set consents to nothing, not even `continue`.
    let consent = crate::evaluation_scheduler::session_boundary(stored.manager_request.as_ref())
        .for_gate(decision_point.gate())
        .evaluate(action.clone());
    let action = match deadline_step(&consent, held) {
        DeadlineStep::Deliver(action) => *action,
        DeadlineStep::Nothing => {
            let reason = match consent {
                ConsentDecision::DeferToHuman(_) => MANAGER_DECISION_NOT_CONSENTED,
                ConsentDecision::Act(_) => MANAGER_DECISION_HELD_ON_QUESTION,
            };
            return Ok(Checked::Deferred(answer(
                ManagerDecisionOutcome::Deferred,
                Some(reason),
            )));
        }
    };
    let outcome = DecisionOutcome {
        situation: decision_point.situation(),
        prompt: AssembledPrompt {
            cache_prefix: String::new(),
            full: String::new(),
        },
        chosen: action.clone(),
        consent: ConsentDecision::Act(action),
    };
    // A budget pause: refused naming the cap that blocks it, or, when none
    // does, released first (`specs/Spend-Circuit-Breakers.md` § "Release
    // when no cap blocks").
    let status = Box::pin(crate::budget_release::admit_continuation(
        state,
        &stored.session,
    ))
    .await?
    .unwrap_or_else(|| stored.session.status.clone());
    crate::session_delivery::deliver_manager_decision(
        state.session_store.clone(),
        state.task_controller.clone(),
        state.db.pool().clone(),
        tenant_ctx.clone(),
        session_id,
        status,
        &decision_point,
        &outcome,
    )
    .await?;
    tracing::info!(
        %session_id,
        item = %request.item_id,
        claimant = %request.claimant,
        %operation_id,
        "a Manager decision sent from another server was delivered"
    );
    Ok(Checked::Delivered(answer(
        ManagerDecisionOutcome::Delivered,
        None,
    )))
}

/// The Manager's decision as the wire carries it; `None` for a reframe or a
/// pass-on, which do not cross to another server: a reframed question is
/// created on the item's task, which is on its owning server, and neither
/// sends anything into the session (`specs/Manager-Agent.md` FM-AREQ55, "An
/// item of another server is not reframed").
pub(crate) fn wire_action(action: &ManagerAction) -> Option<ManagerDecisionAction> {
    Some(ManagerDecisionAction {
        action: match action.action {
            ManagerActionKind::Continue => ManagerDecisionActionKind::Continue,
            ManagerActionKind::ContinueWhileAskingAsync => {
                ManagerDecisionActionKind::ContinueWhileAskingAsync
            }
            ManagerActionKind::AnswerBlockingQuestion => {
                ManagerDecisionActionKind::AnswerBlockingQuestion
            }
            ManagerActionKind::MakeProductDecision => {
                ManagerDecisionActionKind::MakeProductDecision
            }
            ManagerActionKind::Reframe | ManagerActionKind::PassOn => return None,
        },
        message: action.message.clone(),
        feedback_question: action.feedback_question.clone(),
        answer: action.answer.clone(),
        decision: action.decision.clone(),
        rationale: action.rationale.clone(),
    })
}

/// The wire's decision as the Manager made it.
pub(crate) fn manager_action(action: &ManagerDecisionAction) -> ManagerAction {
    ManagerAction {
        action: match action.action {
            ManagerDecisionActionKind::Continue => ManagerActionKind::Continue,
            ManagerDecisionActionKind::ContinueWhileAskingAsync => {
                ManagerActionKind::ContinueWhileAskingAsync
            }
            ManagerDecisionActionKind::AnswerBlockingQuestion => {
                ManagerActionKind::AnswerBlockingQuestion
            }
            ManagerDecisionActionKind::MakeProductDecision => {
                ManagerActionKind::MakeProductDecision
            }
        },
        message: action.message.clone(),
        feedback_question: action.feedback_question.clone(),
        answer: action.answer.clone(),
        decision: action.decision.clone(),
        rationale: action.rationale.clone(),
        reason: None,
        spec_refs: Vec::new(),
        sources: Vec::new(),
        reframed_request_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, header};

    fn with_authorization(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    /// "Who may call": an agent's credentials and a person's UI credentials
    /// are refused; a REST credential, or none on a loopback single-user
    /// server, is not.
    #[test]
    fn agent_and_ui_credentials_are_refused_and_rest_credentials_are_not() {
        for refused in ["AhSessionToken t", "AhSdkToken t", "AhUiToken t"] {
            assert!(
                refused_caller(&with_authorization(refused)).is_some(),
                "{refused} is refused"
            );
        }
        let mut cookie = HeaderMap::new();
        cookie.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}=abc", crate::data_auth::UI_SESSION_COOKIE)).unwrap(),
        );
        assert!(
            refused_caller(&cookie).is_some(),
            "the WebUI's cookie is refused"
        );
        for admitted in ["ApiKey k", "Bearer t"] {
            assert!(
                refused_caller(&with_authorization(admitted)).is_none(),
                "{admitted} is admitted"
            );
        }
        assert!(refused_caller(&HeaderMap::new()).is_none());
    }

    /// The wire form of every Manager action reads back as the same action,
    /// in the Manager's own JSON spelling.
    #[test]
    fn every_manager_action_crosses_the_wire_unchanged() {
        for reply in [
            r#"{"action":"continue","message":"please continue"}"#,
            r#"{"action":"continue_while_asking_async","message":"go on","feedback_question":"DB?"}"#,
            r#"{"action":"answer_blocking_question","answer":"JWT (Recommended)","rationale":"spec"}"#,
            r#"{"action":"make_product_decision","decision":"Adopt B."}"#,
        ] {
            let action = ManagerAction::parse(reply).expect("a Manager reply");
            let wire = wire_action(&action).expect("crosses the wire");
            assert_eq!(
                serde_json::to_value(&wire).unwrap(),
                serde_json::to_value(&action).unwrap(),
                "{reply}"
            );
            assert_eq!(manager_action(&wire), action, "{reply}");
        }
    }

    /// A reframe or a pass-on does not cross to another server
    /// (FM-AREQ55, "An item of another server is not reframed").
    #[test]
    fn a_reframe_or_a_pass_on_does_not_cross_the_wire() {
        for reply in [
            r#"{"action":"reframe","reason":"gap","reframed_request_id":"7"}"#,
            r#"{"action":"pass_on","reason":"the developer's call"}"#,
        ] {
            let action = ManagerAction::parse(reply).expect("a Manager reply");
            assert_eq!(wire_action(&action), None, "{reply}");
        }
    }
}
