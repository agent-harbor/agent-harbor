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

/// Why an answer is not typed into the held question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnswerRefusal {
    /// The answer is malformed or names an option the question does not offer
    /// (a `400`).
    Invalid(String),
    /// A `confirm` answer to a permission gate that offers no option a
    /// confirmation may choose (specs/Agent-Question-Automation.md, rule 3).
    /// Nothing is typed; the gate stays held until an option is named.
    NeedsHumanChoice(String),
}

impl From<String> for AnswerRefusal {
    fn from(message: String) -> Self {
        AnswerRefusal::Invalid(message)
    }
}

impl From<&str> for AnswerRefusal {
    fn from(message: &str) -> Self {
        AnswerRefusal::Invalid(message.to_string())
    }
}

/// What the recorder types for `answer` (the WebUI's per-kind payload, or a
/// bare string): an option's label for a choice (several labels one per
/// line, in the order given), the text for a free-form answer, and for a
/// confirmation the label of the option it chooses.
///
/// On a permission gate (options carrying permission kinds) a confirmation
/// chooses as the automation rules do (specs/Agent-Question-Automation.md,
/// rules 2 and 3): an approval `allow_once` and nothing else, a refusal
/// `reject_once`, else `reject_always`. When the gate offers no such option
/// the answer is refused with [`AnswerRefusal::NeedsHumanChoice`]. On any
/// other question a confirmation types the first option (or `Yes`), and a
/// refusal the second (or `No`).
pub(crate) fn answer_text(
    answer: &Value,
    options: &[SessionAgentQuestionOption],
) -> Result<String, AnswerRefusal> {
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
                    .collect::<Result<Vec<_>, String>>()?;
                if labels.is_empty() {
                    return Err("the answer chooses no option".into());
                }
                return Ok(labels.join("\n"));
            }
            if let Some(Value::Bool(confirm)) = map.get("confirm") {
                if SessionAgentQuestionOption::is_permission_gate(options) {
                    // Rules 2 and 3: an approval is for this gate only, so it
                    // chooses `allow_once` and nothing else; `allow_always` is
                    // chosen only by naming it.
                    let with_kind = |kind: PermissionOptionKind| {
                        options.iter().find(|option| option.permission == Some(kind))
                    };
                    let chosen = if *confirm {
                        with_kind(PermissionOptionKind::AllowOnce)
                    } else {
                        with_kind(PermissionOptionKind::RejectOnce)
                            .or_else(|| with_kind(PermissionOptionKind::RejectAlways))
                    };
                    return chosen.map(|option| option.label.clone()).ok_or_else(|| {
                        AnswerRefusal::NeedsHumanChoice(if *confirm {
                            "This gate offers no option that allows it once. Choose an option \
                             by name."
                                .to_string()
                        } else {
                            "This gate offers no option that rejects it. Choose an option by \
                             name."
                                .to_string()
                        })
                    });
                }
                return Ok(match (options.first(), confirm) {
                    (Some(first), true) => first.label.clone(),
                    (None, true) => "Yes".into(),
                    (_, false) => {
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
    // One answer payload whichever kind of request is held (`optionIds`,
    // `confirm`, `text`); the feedback route's `selectedOptions` and
    // `confirmed` stay accepted (specs/REST-Service/API.md § Answer a held
    // question, the proposed amendment of 2026-12-02).
    request.response = with_both_answer_spellings(request.response);
    match require_tenant_session_row(&state, &tenant_ctx, &session_id).await {
        Ok(()) => {}
        // A daemon's fleet session: its own server holds the question, and
        // answers it (`specs/Inbox-Prioritization.md` § "A fleet's inbox
        // through the local daemon", "Acting on an item").
        Err(ServerError::SessionNotFound(missing)) => {
            let fleet = crate::handlers::fleet_sessions::upstream(&state).and_then(|upstream| {
                let entry = crate::handlers::fleet_sessions::find_fleet_session(
                    upstream.as_ref(),
                    &session_id,
                )?;
                Some((upstream, entry))
            });
            let Some((upstream, entry)) = fleet else {
                return Err(ServerError::SessionNotFound(missing));
            };
            let answer = upstream
                .respond_to_question(&entry.server, &entry.session_id, &request_id, &request)
                .await?;
            return Ok(Json(answer));
        }
        Err(error) => return Err(error),
    }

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

    // A session a daemon runs, on a hub: its recorder is the daemon's, which
    // checks the question is held there and types the answer.
    if let Some(direct) =
        crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id).await?
    {
        return relay_to_origin(
            &state,
            &tenant_ctx,
            &direct.origin_device_id,
            &session_id,
            &request_id,
            request.response,
        )
        .await
        .map(Json);
    }
    answer_held_question_here(&state, &session_id, &request_id, request.response)
        .await
        .map(Json)
}

/// Relay an answer to the question `session_id` holds under `request_id` to
/// the daemon that runs the session (`origin_device_id`), and answer what it
/// answers: its body for a `2xx`, `503` naming any other status, or naming
/// why the daemon could not be reached.
async fn relay_to_origin(
    state: &AppState,
    tenant_ctx: &TenantContext,
    origin_device_id: &str,
    session_id: &str,
    request_id: &str,
    response: Value,
) -> ServerResult<Value> {
    let answer = state
        .daemon_channels
        .request_question_answer(
            tenant_ctx.org_id().as_str(),
            origin_device_id,
            session_id,
            request_id,
            response,
        )
        .await
        .map_err(|error| {
            ServerError::ServiceUnavailable(format!(
                "session {session_id}'s daemon did not take the answer ({}): {error}",
                crate::handlers::direct_sessions::origin_error_code(&error)
            ))
        })?;
    match answer.status {
        200..=299 => Ok(answer.body),
        status => Err(ServerError::ServiceUnavailable(format!(
            "session {session_id}'s daemon answered {status}: {}",
            answer.body
        ))),
    }
}

/// Answer the question this server's recorder of `session_id` holds under
/// `request_id` with `response` (already in both answer spellings): `accepted:
/// true` once the recorder took the keystrokes, or `accepted: false` with the
/// `reason` (`question_not_held`, `needs_a_human_choice`, `no_recorder`). The
/// route's local path, and
/// what a daemon runs for an answer a hub relays to it (never relayed
/// further).
pub async fn answer_held_question_here(
    state: &AppState,
    session_id: &str,
    request_id: &str,
    response: Value,
) -> ServerResult<Value> {
    let (session_id, request_id) = (session_id.to_string(), request_id.to_string());
    // A question the session's recorder parked.
    let events = state.session_store.get_session_events(&session_id).await.map_err(|error| {
        ServerError::Internal(format!(
            "read the events of session {session_id}: {error:#}"
        ))
    })?;
    let Some(question) = held_question(&events, &request_id) else {
        return Ok(refusal(
            &session_id,
            &request_id,
            "question_not_held",
            "This question is not waiting for an answer any more.",
        ));
    };
    let options: Vec<SessionAgentQuestionOption> =
        serde_json::from_slice(&question.options_json).unwrap_or_default();
    let text = match answer_text(&response, &options) {
        Ok(text) => text,
        Err(AnswerRefusal::Invalid(message)) => return Err(ServerError::BadRequest(message)),
        // Nothing is typed: the gate stays held for a person to choose.
        Err(AnswerRefusal::NeedsHumanChoice(message)) => {
            return Ok(refusal(
                &session_id,
                &request_id,
                "needs_a_human_choice",
                message,
            ));
        }
    };
    let Some(controller) = state.task_controller.as_ref() else {
        return Ok(refusal(
            &session_id,
            &request_id,
            "no_recorder",
            "This server runs no sessions, so nothing can take the answer.",
        ));
    };
    if let Err(error) = controller.deliver_question_answer(&session_id, &text).await {
        return Ok(refusal(
            &session_id,
            &request_id,
            "no_recorder",
            format!("The session's recorder could not take the answer: {error:#}"),
        ));
    }
    Ok(json!({
        "sessionId": session_id,
        "request": request_id,
        "accepted": true,
        "deliverer": "human",
    }))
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
    }

    /// On a permission gate a confirmation chooses only `allow_once` (an
    /// approval) or `reject_once`, else `reject_always` (a refusal), wherever
    /// the gate lists them (specs/Agent-Question-Automation.md, rule 3). It
    /// never chooses `allow_always`, nor the gate's first option: a gate that
    /// offers no option the confirmation may choose refuses the answer, and
    /// naming an option still chooses it (rule 1).
    ///
    /// Falsifying mutations (each turns this test red): an approval that falls
    /// back to any option that allows; a confirmation that falls back to the
    /// first option on a gate; a gate answered as a question without
    /// permission kinds.
    #[test]
    fn a_confirmation_never_chooses_allow_always() {
        let always = || option("a", "Always", Some(PermissionOptionKind::AllowAlways));
        let shapes: Vec<(&str, Vec<SessionAgentQuestionOption>)> = vec![
            ("allow_always alone", vec![always()]),
            (
                "allow_always and reject_once",
                vec![
                    always(),
                    option("r", "Reject", Some(PermissionOptionKind::RejectOnce)),
                ],
            ),
            (
                "an option without a kind first, then allow_always",
                vec![option("k", "Always allow", None), always()],
            ),
            (
                "reject_always, then allow_always",
                vec![
                    option("n", "Never", Some(PermissionOptionKind::RejectAlways)),
                    always(),
                ],
            ),
        ];
        for (shape, gate) in &shapes {
            let chosen = answer_text(&json!({ "confirm": true }), gate);
            assert!(
                matches!(chosen, Err(AnswerRefusal::NeedsHumanChoice(_))),
                "{shape}: a confirmation on a gate that offers no allow_once gave {chosen:?}, \
                 not a refusal that needs a human choice"
            );
        }
        assert_eq!(
            answer_text(&json!({ "confirm": false }), &shapes[1].1).unwrap(),
            "Reject"
        );
        assert_eq!(
            answer_text(&json!({ "confirm": false }), &shapes[3].1).unwrap(),
            "Never"
        );
        assert!(matches!(
            answer_text(&json!({ "confirm": false }), &shapes[0].1),
            Err(AnswerRefusal::NeedsHumanChoice(_))
        ));
        assert_eq!(
            answer_text(&json!({ "optionIds": ["a"] }), &shapes[0].1).unwrap(),
            "Always",
            "naming the option chooses it"
        );

        let always_listed_first = vec![
            always(),
            option("y", "Once", Some(PermissionOptionKind::AllowOnce)),
            option("r", "Reject", Some(PermissionOptionKind::RejectOnce)),
        ];
        assert_eq!(
            answer_text(&json!({ "confirm": true }), &always_listed_first).unwrap(),
            "Once"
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
