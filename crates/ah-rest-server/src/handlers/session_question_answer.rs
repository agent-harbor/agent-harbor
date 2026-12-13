// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/feedback/{request}/respond`: a person's answer
//! to a question a session is held on (specs/Agent-Question-Automation.md
//! AQA-AREQ1 and AQA-AREQ2; specs/REST-Service/API.md § Answer a held
//! question).
//!
//! - A `request` that is one of the session's feedback requests is answered as
//!   the task-scoped route answers it.
//! - Any other `request` is a question the session's recorder parked (a native
//!   TUI's question, `<session>:native-question:<n>`): the answer is mapped
//!   onto the parked question's option labels and handed to the recorder as
//!   `DeliverQuestionAnswer`, which drives it into the agent's terminal,
//!   marks the session attended and resumes it as `Human`.
//!
//! A refusal that is not the caller's fault is `200 { accepted: false,
//! reason, message }`; the WebUI shows `message` (AQA-AREQ3).

use ah_domain_types::session_event::{PermissionOptionKind, SessionAgentQuestionOption};
use ah_local_db::{FeedbackRequestId, FeedbackRequestStore, TenantContext};
use ah_rest_api_contract::{RespondToFeedbackRequest, SessionEvent};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde_json::{Value, json};

use crate::ServerResult;
use crate::error::ServerError;
use crate::handlers::sessions::require_tenant_session_row;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::state::AppState;

/// `200 { accepted: false, reason, message }`.
fn refusal(session_id: &str, request: &str, reason: &str, message: impl Into<String>) -> Value {
    json!({
        "sessionId": session_id,
        "request": request,
        "accepted": false,
        "reason": reason,
        "message": message.into(),
    })
}

/// The parked question `request` names, if the session is still held on it:
/// its last `agent_question` with that request, not followed by a resume.
pub(crate) fn held_question<'a>(
    events: &'a [SessionEvent],
    request: &str,
) -> Option<&'a ah_rest_api_contract::SessionAgentQuestionEvent> {
    let index = events.iter().rposition(|event| {
        matches!(event, SessionEvent::AgentQuestion(question) if question.request == request.as_bytes())
    })?;
    let resumed = events[index + 1..]
        .iter()
        .any(|event| matches!(event, SessionEvent::SessionResumed(_)));
    if resumed {
        return None;
    }
    match &events[index] {
        SessionEvent::AgentQuestion(question) => Some(question),
        _ => None,
    }
}

/// What the recorder types for `answer` (the WebUI's per-kind payload, or a
/// bare string): an option's label for a choice (several labels one per
/// line, in the order given), the text for a free-form answer, and for a confirmation the
/// label of the option that allows (or rejects), else `Yes` / `No`.
pub(crate) fn answer_text(
    answer: &Value,
    options: &[SessionAgentQuestionOption],
) -> Result<String, String> {
    let label_of = |id: &str| {
        options
            .iter()
            .find(|option| option.id.as_deref() == Some(id) || option.label == id)
            .map(|option| option.label.clone())
            .ok_or_else(|| format!("the question offers no option `{id}`"))
    };
    match answer {
        Value::String(text) if !text.trim().is_empty() => Ok(text.trim().to_string()),
        Value::Object(map) => {
            if let Some(Value::String(text)) = map.get("text") {
                let text = text.trim();
                if text.is_empty() {
                    return Err("the answer's text is empty".into());
                }
                return Ok(text.to_string());
            }
            if let Some(Value::Array(ids)) = map.get("optionIds") {
                let labels = ids
                    .iter()
                    .map(|id| id.as_str().ok_or_else(|| "an option id is not a string".to_string()))
                    .map(|id| id.and_then(&label_of))
                    .collect::<Result<Vec<_>, _>>()?;
                if labels.is_empty() {
                    return Err("the answer chooses no option".into());
                }
                return Ok(labels.join("\n"));
            }
            if let Some(Value::Bool(confirm)) = map.get("confirm") {
                // An approval is for this gate only: `allow_once` before any
                // other option that allows (never `allow_always` first).
                let pick = |wanted: &dyn Fn(PermissionOptionKind) -> bool| {
                    options.iter().find(|option| option.permission.is_some_and(wanted))
                };
                let chosen = if *confirm {
                    pick(&|kind| kind == PermissionOptionKind::AllowOnce)
                        .or_else(|| pick(&|kind| kind.allows()))
                } else {
                    pick(&|kind| kind == PermissionOptionKind::RejectOnce)
                        .or_else(|| pick(&|kind| !kind.allows()))
                };
                return Ok(match (chosen, options.first(), confirm) {
                    (Some(option), _, _) => option.label.clone(),
                    (None, Some(first), true) => first.label.clone(),
                    (None, _, true) => "Yes".into(),
                    (None, _, false) => {
                        options.get(1).map_or_else(|| "No".to_string(), |o| o.label.clone())
                    }
                });
            }
            Err("the answer is not `{text}`, `{optionIds}` or `{confirm}`".into())
        }
        _ => Err("the answer is empty".into()),
    }
}

/// Whether `request` is a permission gate the session is held on (its options
/// carry ACP permission kinds). The Manager's consent to answer one is
/// `permissions`, not `questions`.
pub(crate) async fn request_is_permission_gate(
    state: &AppState,
    session_id: &str,
    request: &str,
) -> ServerResult<bool> {
    let events = state.session_store.get_session_events(session_id).await.map_err(|error| {
        ServerError::Internal(format!(
            "read the events of session {session_id}: {error:#}"
        ))
    })?;
    Ok(held_question(&events, request).is_some_and(|question| {
        let options: Vec<SessionAgentQuestionOption> =
            serde_json::from_slice(&question.options_json).unwrap_or_default();
        SessionAgentQuestionOption::is_permission_gate(&options)
    }))
}

/// Whether `session_id` is held on `request`: a question it parked on and has
/// not resumed from. A feedback request it is not held on is async: it sent
/// the request and kept working, and its answer is the `feedback` category's
/// act, not the `questions` one (`specs/Manager-Agent.md` § The evaluation
/// scheduler, q7).
pub(crate) async fn request_is_held(
    state: &AppState,
    session_id: &str,
    request: &str,
) -> ServerResult<bool> {
    let events = state.session_store.get_session_events(session_id).await.map_err(|error| {
        ServerError::Internal(format!(
            "read the events of session {session_id}: {error:#}"
        ))
    })?;
    Ok(held_question(&events, request).is_some())
}

/// Handler: `POST /api/v1/sessions/{id}/feedback/{request}/respond`.
pub async fn respond_to_session_question(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((session_id, request_id)): Path<(String, String)>,
    Json(mut request): Json<RespondToFeedbackRequest>,
) -> ServerResult<Json<Value>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    // One answer payload whichever kind of request is held (`optionIds`,
    // `confirm`, `text`); the feedback route's `selectedOptions` and
    // `confirmed` stay accepted (specs/REST-Service/API.md § Answer a held
    // question, the proposed amendment of 2026-12-02).
    request.response = with_both_answer_spellings(request.response);

    // A feedback request of this session: the task-scoped route's answer.
    if let Ok(fid) = request_id.parse::<i64>() {
        let store = FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx);
        if let Some(record) = store.get(FeedbackRequestId(fid)).await? {
            if record.session_id.as_deref() == Some(session_id.as_str()) {
                let answered = crate::handlers::feedback::respond_to_feedback(
                    Extension(tenant_ctx),
                    Extension(principal),
                    Extension(authenticated),
                    State(state),
                    Path((record.task_id.clone(), request_id.clone())),
                    Json(request),
                )
                .await;
                return match answered {
                    Ok(Json(response)) => {
                        let mut body = serde_json::to_value(response).map_err(|error| {
                            ServerError::Internal(format!("serialize the feedback answer: {error}"))
                        })?;
                        body["accepted"] = Value::Bool(true);
                        body["sessionId"] = Value::String(session_id);
                        body["request"] = Value::String(request_id);
                        Ok(Json(body))
                    }
                    Err(ServerError::Conflict(message)) => Ok(Json(refusal(
                        &session_id,
                        &request_id,
                        "question_not_held",
                        message,
                    ))),
                    Err(error) => Err(error),
                };
            }
        }
    }

    // A question the session's recorder parked.
    let events = state.session_store.get_session_events(&session_id).await.map_err(|error| {
        ServerError::Internal(format!(
            "read the events of session {session_id}: {error:#}"
        ))
    })?;
    let Some(question) = held_question(&events, &request_id) else {
        return Ok(Json(refusal(
            &session_id,
            &request_id,
            "question_not_held",
            "This question is not waiting for an answer any more.",
        )));
    };
    let options: Vec<SessionAgentQuestionOption> =
        serde_json::from_slice(&question.options_json).unwrap_or_default();
    let text = answer_text(&request.response, &options).map_err(ServerError::BadRequest)?;
    let Some(controller) = state.task_controller.as_ref() else {
        return Ok(Json(refusal(
            &session_id,
            &request_id,
            "no_recorder",
            "This server runs no sessions, so nothing can take the answer.",
        )));
    };
    if let Err(error) = controller.deliver_question_answer(&session_id, &text).await {
        return Ok(Json(refusal(
            &session_id,
            &request_id,
            "no_recorder",
            format!("The session's recorder could not take the answer: {error:#}"),
        )));
    }
    Ok(Json(json!({
        "sessionId": session_id,
        "request": request_id,
        "accepted": true,
        "deliverer": "human",
    })))
}

/// `response` with each answer key in both spellings: the canonical
/// `optionIds` and `confirm`, and the feedback route's `selectedOptions` and
/// `confirmed`. Whichever is present fills the other, so a held question of
/// either kind reads the answer in the spelling it expects. A key already
/// given in both spellings is left as given.
pub(crate) fn with_both_answer_spellings(mut response: Value) -> Value {
    if let Value::Object(map) = &mut response {
        for (canonical, feedback) in [("optionIds", "selectedOptions"), ("confirm", "confirmed")] {
            match (map.get(canonical).cloned(), map.get(feedback).cloned()) {
                (Some(value), None) => {
                    map.insert(feedback.to_string(), value);
                }
                (None, Some(value)) => {
                    map.insert(canonical.to_string(), value);
                }
                _ => {}
            }
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(
        id: &str,
        label: &str,
        permission: Option<PermissionOptionKind>,
    ) -> SessionAgentQuestionOption {
        serde_json::from_value(json!({ "id": id, "label": label }))
            .map(|mut o: SessionAgentQuestionOption| {
                o.permission = permission;
                o
            })
            .unwrap()
    }

    #[test]
    fn answers_map_onto_the_labels_the_recorder_types() {
        let options = vec![
            option("a", "Developer ID", None),
            option("b", "Ad-hoc", None),
        ];
        assert_eq!(
            answer_text(&json!({ "optionIds": ["b"] }), &options).unwrap(),
            "Ad-hoc"
        );
        assert_eq!(
            answer_text(&json!({ "optionIds": ["a", "Ad-hoc"] }), &options).unwrap(),
            "Developer ID\nAd-hoc"
        );
        assert_eq!(
            answer_text(&json!({ "text": " ship it " }), &options).unwrap(),
            "ship it"
        );
        assert_eq!(answer_text(&json!("plain"), &options).unwrap(), "plain");
        assert!(answer_text(&json!({ "optionIds": ["zzz"] }), &options).is_err());
        assert!(answer_text(&json!({ "optionIds": [] }), &options).is_err());
        assert!(answer_text(&json!({}), &options).is_err());
    }

    #[test]
    fn a_question_is_held_until_the_session_resumes() {
        use ah_rest_api_contract::{SessionAgentQuestionKind, SessionDeliverer};
        let options = vec![option("a", "Yes", None)];
        let asked = SessionEvent::agent_question(
            "s:native-question:1",
            SessionAgentQuestionKind::SingleChoice,
            "Proceed?",
            &options,
            1,
        );
        let events = vec![asked.clone()];
        let held = held_question(&events, "s:native-question:1").expect("held");
        let parsed: Vec<SessionAgentQuestionOption> =
            serde_json::from_slice(&held.options_json).unwrap();
        assert_eq!(parsed[0].label, "Yes");
        assert!(held_question(&events, "s:native-question:2").is_none());
        let resumed = vec![
            asked.clone(),
            SessionEvent::session_resumed(SessionDeliverer::Human, 2),
        ];
        assert!(held_question(&resumed, "s:native-question:1").is_none());
        // Asked again after a resume: held again.
        let again = vec![
            asked.clone(),
            SessionEvent::session_resumed(SessionDeliverer::Human, 2),
            asked,
        ];
        assert!(held_question(&again, "s:native-question:1").is_some());
    }

    #[test]
    fn an_approval_never_picks_allow_always_ahead_of_allow_once() {
        let gate = vec![
            option("a", "Always", Some(PermissionOptionKind::AllowAlways)),
            option("n", "Never", Some(PermissionOptionKind::RejectAlways)),
            option("y", "Once", Some(PermissionOptionKind::AllowOnce)),
            option("r", "Reject once", Some(PermissionOptionKind::RejectOnce)),
        ];
        assert_eq!(
            answer_text(&json!({ "confirm": true }), &gate).unwrap(),
            "Once"
        );
        assert_eq!(
            answer_text(&json!({ "confirm": false }), &gate).unwrap(),
            "Reject once"
        );
        let only_always = vec![option(
            "a",
            "Always",
            Some(PermissionOptionKind::AllowAlways),
        )];
        assert_eq!(
            answer_text(&json!({ "confirm": true }), &only_always).unwrap(),
            "Always"
        );
    }

    #[test]
    fn a_confirmation_chooses_the_gate_option_that_allows_or_rejects() {
        let gate = vec![
            option("y", "Allow once", Some(PermissionOptionKind::AllowOnce)),
            option("n", "Reject", Some(PermissionOptionKind::RejectOnce)),
        ];
        assert_eq!(
            answer_text(&json!({ "confirm": true }), &gate).unwrap(),
            "Allow once"
        );
        assert_eq!(
            answer_text(&json!({ "confirm": false }), &gate).unwrap(),
            "Reject"
        );
        assert_eq!(
            answer_text(&json!({ "confirm": true }), &[]).unwrap(),
            "Yes"
        );
        assert_eq!(
            answer_text(&json!({ "confirm": false }), &[]).unwrap(),
            "No"
        );
    }

    /// Note 743, finding (3): one answer payload for both kinds of held
    /// request. The canonical `optionIds` / `confirm` reach a feedback
    /// request, which reads `selectedOptions` / `confirmed`, and the feedback
    /// spelling reaches a parked question, which reads `optionIds` /
    /// `confirm`. Control: a free-form `text` answer passes unchanged.
    ///
    /// @tag ah-rest-server questions
    /// @spec specs/REST-Service/API.md#answer-a-held-question
    #[test]
    fn either_answer_spelling_reaches_either_kind_of_request() {
        use ah_rest_api_contract::{FeedbackType, RespondToFeedbackRequest};
        let feedback_options: Vec<ah_rest_api_contract::FeedbackOption> = serde_json::from_value(
            json!([{"id": "a", "label": "Developer ID"}, {"id": "b", "label": "Ad-hoc"}]),
        )
        .expect("feedback options");
        let canonical = with_both_answer_spellings(json!({"optionIds": ["b"]}));
        let as_feedback = RespondToFeedbackRequest {
            response: canonical,
            comment: None,
        };
        assert!(
            as_feedback
                .validate_for_feedback(FeedbackType::Options, Some(&feedback_options))
                .is_ok(),
            "a feedback request takes the canonical optionIds"
        );
        let confirm = with_both_answer_spellings(json!({"confirm": true}));
        assert!(
            RespondToFeedbackRequest {
                response: confirm,
                comment: None
            }
            .validate_for_feedback(FeedbackType::Confirmation, None)
            .is_ok(),
            "a feedback confirmation takes the canonical confirm"
        );

        let options = vec![
            option("a", "Developer ID", None),
            option("b", "Ad-hoc", None),
        ];
        let feedback_spelling = with_both_answer_spellings(json!({"selectedOptions": ["b"]}));
        assert_eq!(
            answer_text(&feedback_spelling, &options).expect("a parked question takes it"),
            "Ad-hoc"
        );
        let gate = vec![
            option("y", "Allow once", Some(PermissionOptionKind::AllowOnce)),
            option("n", "Reject", Some(PermissionOptionKind::RejectOnce)),
        ];
        let confirmed = with_both_answer_spellings(json!({"confirmed": false}));
        assert_eq!(
            answer_text(&confirmed, &gate).expect("a parked gate takes it"),
            "Reject"
        );

        assert_eq!(
            with_both_answer_spellings(json!({"text": "v2"})),
            json!({"text": "v2"})
        );
    }
}
