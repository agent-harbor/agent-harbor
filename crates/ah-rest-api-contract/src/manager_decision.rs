// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/manager-decision`: a Manager's scheduler on
//! another server sends the decision it made about an item of this server's
//! session (`specs/REST-Service/API.md` § Deliver a Manager decision;
//! `specs/Manager-Agent.md` § The evaluation scheduler, "Sessions on other
//! servers", "Only the decision crosses the substrate").
//!
//! Only the decision crosses servers. The owner of the session is the
//! authority over its wait and its consent: it checks that the claim is held
//! by the sender, that the session still waits on the item, and that the
//! session's own `manager` block permits the action, and then delivers it as
//! its own scheduler would.

use serde::{Deserialize, Serialize};

use crate::{InboxClaim, InboxItemKind};

/// The kind of decision a Manager made: the four actions of
/// `specs/Manager-Agent.md` § "The decision the Manager is asked to make".
/// The same wire tags as the Manager's own decision (`ManagerActionKind` in
/// `ah-manager-agent`, which this contract crate cannot depend on).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ManagerDecisionActionKind {
    /// Continue the campaign, with a short steer.
    Continue,
    /// Continue while an async feedback question is left open for the user.
    ContinueWhileAskingAsync,
    /// Answer the question the agent is blocked on.
    AnswerBlockingQuestion,
    /// Decide an open product question.
    MakeProductDecision,
}

/// The Manager's decision (`ManagerAction`), in the form its reply carries
/// it: `{"action": "answer_blocking_question", "answer": "…"}`. The fields
/// keep the Manager's own snake_case spelling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ManagerDecisionAction {
    /// Which of the four actions was chosen.
    pub action: ManagerDecisionActionKind,
    /// The steer or continue message (`continue`,
    /// `continue_while_asking_async`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The async feedback question (`continue_while_asking_async`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_question: Option<String>,
    /// The answer to the blocking question (`answer_blocking_question`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The product decision (`make_product_decision`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// A short rationale, for the timeline and logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

/// Body of `POST /api/v1/sessions/{id}/manager-decision`, and the `request`
/// of the daemon-channel request kind `managerDecision`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ManagerDecisionDelivery {
    /// The inbox item the decision was made for, as `GET /api/v1/inbox`
    /// listed it (`<session id>@<ms>`).
    pub item_id: String,
    /// The request the session parked under, when the item has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The item's kind when the decision was made: a wait refines in place,
    /// and a decision for an ended turn must not reach a question.
    pub kind: InboxItemKind,
    /// The Manager's decision.
    pub action: ManagerDecisionAction,
    /// The key the decision's claim was taken under
    /// (`evaluation-scheduler:<instance id>`).
    pub claimant: String,
    /// Names the delivery, so a retry is delivered at most once. A server
    /// that relays the decision always sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

/// What became of a decision the owner accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ManagerDecisionOutcome {
    /// Delivered to the session, as from the Manager.
    Delivered,
    /// Not delivered: the session's own consent does not permit it
    /// ([`ManagerDecisionDeliveryResponse::reason`]).
    Deferred,
}

/// `reason` of a decision deferred because the session's stored `manager`
/// block does not permit the action.
pub const MANAGER_DECISION_NOT_CONSENTED: &str = "not_consented";

/// `reason` of a decision deferred because the session is held on its
/// question and the decision does not answer it: whatever reached the
/// session would be taken as its reply
/// (`specs/Agent-Question-Automation.md` § Delivering to a held question).
pub const MANAGER_DECISION_HELD_ON_QUESTION: &str = "held_on_question";

/// `200 OK` of `POST /api/v1/sessions/{id}/manager-decision`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ManagerDecisionDeliveryResponse {
    pub session_id: String,
    pub item_id: String,
    /// The delivery's operation id: the caller's, or one the server drew.
    pub operation_id: String,
    pub outcome: ManagerDecisionOutcome,
    /// Why a deferred decision was not delivered
    /// ([`MANAGER_DECISION_NOT_CONSENTED`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `code` of a `409` for a decision whose claim the sender does not hold.
pub const MANAGER_DECISION_CLAIM_NOT_HELD: &str = "claim_not_held";

/// `code` of a `409` for a decision about a wait the session is no longer in.
pub const MANAGER_DECISION_NO_LONGER_WAITING: &str = "no_longer_waiting";

/// The body of a `409` refusal of a decision: nothing was delivered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ManagerDecisionRefusal {
    /// [`MANAGER_DECISION_CLAIM_NOT_HELD`] or
    /// [`MANAGER_DECISION_NO_LONGER_WAITING`].
    pub code: String,
    /// A sentence for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The item's current claim, when another claimant holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<InboxClaim>,
}

/// What `POST /api/v1/sessions/{id}/manager-decision` answered a client: the
/// owner's verdict (`200`) or its refusal (`409`), both answers rather than
/// errors. Any other status is an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagerDecisionAnswer {
    /// Delivered, or deferred for the session's consent.
    Answered(ManagerDecisionDeliveryResponse),
    /// Refused: the claim is not held, or the session no longer waits.
    Refused(ManagerDecisionRefusal),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delivery_round_trips_with_the_spec_field_names() {
        let delivery = ManagerDecisionDelivery {
            item_id: "s@1793826000000".to_string(),
            request_id: Some("toolu_1".to_string()),
            kind: InboxItemKind::BlockedQuestion,
            action: ManagerDecisionAction {
                action: ManagerDecisionActionKind::AnswerBlockingQuestion,
                message: None,
                feedback_question: None,
                answer: Some("JWT (Recommended)".to_string()),
                decision: None,
                rationale: None,
            },
            claimant: "evaluation-scheduler:abc".to_string(),
            operation_id: Some("sdo-1".to_string()),
        };
        let json = serde_json::to_value(&delivery).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "itemId": "s@1793826000000",
                "requestId": "toolu_1",
                "kind": "blocked_question",
                "action": {"action": "answer_blocking_question", "answer": "JWT (Recommended)"},
                "claimant": "evaluation-scheduler:abc",
                "operationId": "sdo-1",
            })
        );
        let back: ManagerDecisionDelivery = serde_json::from_value(json).unwrap();
        assert_eq!(back, delivery);
    }

    #[test]
    fn a_delivery_without_its_optional_fields_reads() {
        let delivery: ManagerDecisionDelivery = serde_json::from_value(serde_json::json!({
            "itemId": "s@1",
            "kind": "ended_turn",
            "action": {"action": "continue", "message": "please continue",
                       "feedback_question": null},
            "claimant": "c",
        }))
        .unwrap();
        assert_eq!(delivery.request_id, None);
        assert_eq!(delivery.operation_id, None);
        assert_eq!(delivery.action.action, ManagerDecisionActionKind::Continue);
        assert_eq!(delivery.action.message.as_deref(), Some("please continue"));
    }

    #[test]
    fn the_answer_and_the_refusal_round_trip_with_the_spec_field_names() {
        let answered = ManagerDecisionDeliveryResponse {
            session_id: "s".to_string(),
            item_id: "s@1".to_string(),
            operation_id: "sdo-1".to_string(),
            outcome: ManagerDecisionOutcome::Deferred,
            reason: Some(MANAGER_DECISION_NOT_CONSENTED.to_string()),
        };
        let json = serde_json::to_value(&answered).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"sessionId": "s", "itemId": "s@1", "operationId": "sdo-1",
                               "outcome": "deferred", "reason": "not_consented"})
        );
        assert_eq!(
            serde_json::from_value::<ManagerDecisionDeliveryResponse>(json).unwrap(),
            answered
        );
        let refusal: ManagerDecisionRefusal = serde_json::from_value(serde_json::json!({
            "code": "claim_not_held",
            "claim": {"claimant": "evaluation-scheduler:other",
                      "expiresAt": "2026-11-25T10:00:00Z"},
        }))
        .unwrap();
        assert_eq!(refusal.code, MANAGER_DECISION_CLAIM_NOT_HELD);
        assert_eq!(
            refusal.claim.map(|claim| claim.claimant).as_deref(),
            Some("evaluation-scheduler:other")
        );
    }
}
