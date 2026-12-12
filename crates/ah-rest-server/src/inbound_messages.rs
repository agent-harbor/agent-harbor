// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The REST server's producers for **class 3** of the agent notification
//! channel (`specs/Agent-Notification-Channel.md` § "3. Messages addressed to
//! this agent"): `feedback.responded`, `manager.corrected` and
//! `session.messaged` (ANC-AREQ7).
//!
//! ## One detector for both: a delivery addressed to the agent was finalized
//!
//! Both messages reach an agent the same way — as a durable session delivery
//! operation (`session_delivery_operations`) that the inbox finalizes once the
//! agent's transport acknowledged it — and every finalization path converges
//! on one projection step (`session_delivery::project_finalized_operation`):
//! the live prompt route, the queued materializer, the Manager's
//! `FeedbackAnswerSink`, an operator reconciliation and the startup recovery
//! sweep. That step calls [`publish_for_finalized_delivery`], so there is one
//! detector and no path that forgets it.
//!
//! What the operation **is** decides the kind:
//!
//! | Operation                                              | Kind                 |
//! | ------------------------------------------------------ | -------------------- |
//! | `completion = feedback`                                | `feedback.responded` |
//! | `completion = direct`, delivered by the Manager Agent  | `manager.corrected`  |
//! | `completion = direct`, delivered on the channel        | `session.messaged`   |
//! | anything else (a human's prompt, a typed message, …)   | nothing              |
//!
//! Publishing at finalization, not at acceptance, is what makes the pointer
//! resolve: the feedback row is `answered` (so `ah feedback show` returns the
//! response) and the operation is `delivered` (so `ah session delivery`
//! returns the correction) exactly when the event exists.
//!
//! ## Idempotent by construction
//!
//! The projection step runs again after a crash before its checkpoint, so a
//! publish may repeat. Every event here is keyed by its request — the feedback
//! id, the delivery operation id — so a repeat refreshes the one entry in
//! place and costs the reader nothing.
//!
//! ## Never the words
//!
//! The operation carries the message text and the feedback completion carries
//! the response; both are handed to the composers in
//! `ah_notification_routing::agent_session_inbound`, which never read them.

use ah_local_db::{SessionDeliveryCompletion, SessionDeliveryOperation};
use ah_notification_routing::{
    AgentSessionProgress, AnsweredFeedback, InboundPublishError, ManagerCorrection, MessageSender,
    Responder, SessionMessage,
};

/// Who delivered a durable session delivery operation, as its recorded
/// identity says.
///
/// Read from the operation's `idempotency_key`, which is the complete
/// caller-controlled identity the journal stored with it: the shared delivery
/// path records `deliverer` and `historyActor`, and the prompt endpoint
/// records the authorized `from` participant. All three spellings of "the
/// Manager Agent" are recognised, because a Manager decision travels the
/// former and `ah session prompt --as manager` the latter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliverySender {
    /// The Manager Agent.
    Manager,
    /// A human (WebUI, TUI, chat, `ah session prompt`).
    Human,
    /// Agent Harbor itself, a peer agent, or an automation.
    System,
    /// The recorded identity names no sender this recognises.
    Unknown,
}

impl DeliverySender {
    /// The stable spelling the REST read-back returns.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Manager => "manager",
            Self::Human => "human",
            Self::System => "system",
            Self::Unknown => "unknown",
        }
    }
}

/// Classify `operation`'s sender from its recorded identity.
#[must_use]
pub fn delivery_sender(operation: &SessionDeliveryOperation) -> DeliverySender {
    let Ok(identity) = serde_json::from_str::<serde_json::Value>(&operation.idempotency_key) else {
        return DeliverySender::Unknown;
    };
    let field = |path: &[&str]| {
        path.iter()
            .try_fold(&identity, |value, key| value.get(*key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_ascii_lowercase)
    };
    let actor = field(&["historyActor"]);
    let deliverer = field(&["deliverer"]);
    let from_kind = field(&["from", "kind"]);
    let named = |name: &str| {
        actor.as_deref() == Some(name)
            || deliverer.as_deref() == Some(name)
            || from_kind.as_deref() == Some(name)
    };
    if named("manager") {
        return DeliverySender::Manager;
    }
    // A session the server authenticated by its own token (ANC-AREQ7): an
    // agent, whatever the prompt route records beside it.
    if identity.get("fromSession").is_some_and(serde_json::Value::is_object) {
        return DeliverySender::System;
    }
    // The deliverer and the participant kind outrank the history actor: a
    // peer agent's message is recorded with `historyActor = "user"` because
    // it enters the transcript as input, not because a human sent it.
    if deliverer.as_deref() == Some("system")
        || matches!(
            from_kind.as_deref(),
            Some("peer_agent" | "agent" | "system")
        )
    {
        return DeliverySender::System;
    }
    if deliverer.as_deref() == Some("human")
        || matches!(
            from_kind.as_deref(),
            Some("owner" | "collaborator" | "channel_participant" | "channel")
        )
        || actor.as_deref() == Some("user")
        // The prompt endpoint without `from` attributes the delivery to its
        // caller, a human, and records only the prompt.
        || identity.get("prompt").is_some()
    {
        return DeliverySender::Human;
    }
    DeliverySender::Unknown
}

/// The role a message delivered on a session's notification channel names its
/// sender by, when it is a sender the channel carries (ANC-AREQ7): another
/// agent or Agent Harbor itself. `None` for a human, the Manager Agent (whose
/// correction keeps `manager.corrected`) and an unrecognised sender: their
/// prompts stay turns.
///
/// Only roles the hub vouches for count: `deliverer` is recorded by the
/// server's own route, and a non-owner `from.kind` is accepted only from a
/// credential that may assert it (`authorize_prompt_from`). Neither is an
/// identity the hub authenticated, so the message is a pointer.
#[must_use]
pub fn channel_sender(operation: &SessionDeliveryOperation) -> Option<MessageSender> {
    if !matches!(operation.completion, SessionDeliveryCompletion::Direct)
        || delivery_sender(operation) != DeliverySender::System
    {
        return None;
    }
    let identity = serde_json::from_str::<serde_json::Value>(&operation.idempotency_key).ok()?;
    // The sender the server recorded from a session's own token: named by
    // that record, and its words ride inline (ANC-AREQ7).
    if let Some(session) = identity.get("fromSession").filter(|value| value.is_object()) {
        let field =
            |name: &str| session.get(name).and_then(serde_json::Value::as_str).map(str::to_string);
        if let Some(session_id) = field("id") {
            return Some(MessageSender::Session {
                name: field("name").unwrap_or_else(|| session_id.clone()),
                host: field("host"),
                session_id,
            });
        }
    }
    let from_kind = identity
        .get("from")
        .and_then(|from| from.get("kind"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase);
    Some(match from_kind.as_deref() {
        Some("peer_agent" | "agent") => MessageSender::Agent,
        _ => MessageSender::Automation,
    })
}

/// What a finalized delivery publishes, before the feedback record is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundMessage {
    /// A parked feedback request was answered.
    FeedbackResponded {
        /// The request's id.
        feedback_id: i64,
        /// Who answered.
        responder: Responder,
    },
    /// The Manager Agent corrected or redirected the session.
    ManagerCorrected,
    /// A message was delivered on the session's notification channel.
    SessionMessaged {
        /// Who sent it.
        sender: MessageSender,
    },
}

/// The class-3 message `operation` is, if any. Only a **delivered** operation
/// is a message the agent received.
#[must_use]
pub fn classify(operation: &SessionDeliveryOperation) -> Option<InboundMessage> {
    if operation.state != ah_local_db::SessionDeliveryState::Delivered {
        return None;
    }
    match &operation.completion {
        SessionDeliveryCompletion::Feedback {
            feedback_id,
            responder_user_id,
            ..
        } => Some(InboundMessage::FeedbackResponded {
            feedback_id: *feedback_id,
            responder: match (responder_user_id, delivery_sender(operation)) {
                (Some(user), _) => Responder::from_user_id(Some(user)),
                (None, DeliverySender::Manager) => Responder::ManagerAgent,
                (None, _) => Responder::UnidentifiedHuman,
            },
        }),
        SessionDeliveryCompletion::Direct
            if operation.delivery_evidence.as_deref()
                == Some(ah_local_db::DELIVERY_EVIDENCE_CHANNEL) =>
        {
            // Delivered on the channel and nowhere else: the pointer is the
            // delivery. A sender the routing would not have chosen the
            // channel for is still named, as unidentified.
            Some(InboundMessage::SessionMessaged {
                sender: channel_sender(operation).unwrap_or(MessageSender::Unidentified),
            })
        }
        SessionDeliveryCompletion::Direct => (delivery_sender(operation)
            == DeliverySender::Manager)
            .then_some(InboundMessage::ManagerCorrected),
        SessionDeliveryCompletion::Suggestion { .. } => None,
    }
}

/// Publish the class-3 event a finalized `operation` amounts to, into the
/// queue of the session it was delivered to.
///
/// `task_of_feedback` resolves a feedback request's task — `ah feedback show`
/// needs it — through the caller's tenant-scoped store. `Ok(None)` when the
/// operation is no class-3 message, or names a feedback request that no longer
/// exists (a pointer that would not resolve is worth less than none).
pub async fn publish_for_finalized_delivery<F, Fut>(
    publisher: &AgentSessionProgress,
    operation: &SessionDeliveryOperation,
    task_of_feedback: F,
) -> Result<Option<ah_notification_routing::NotificationEvent>, InboundPublishError>
where
    F: FnOnce(i64) -> Fut,
    Fut: std::future::Future<Output = Option<String>>,
{
    let Some(message) = classify(operation) else {
        return Ok(None);
    };
    match message {
        InboundMessage::FeedbackResponded {
            feedback_id,
            responder,
        } => {
            let Some(task_id) = task_of_feedback(feedback_id).await else {
                tracing::debug!(
                    component = "ah-rest-server",
                    operation = "inbound_messages",
                    feedback_id,
                    delivery_operation_id = %operation.operation_id,
                    "the answered feedback request is gone; publishing no feedback.responded"
                );
                return Ok(None);
            };
            let (response, comment) = match &operation.completion {
                SessionDeliveryCompletion::Feedback {
                    response_json,
                    response_comment,
                    ..
                } => (
                    serde_json::from_str(response_json).unwrap_or(serde_json::Value::Null),
                    response_comment.clone(),
                ),
                _ => (serde_json::Value::Null, None),
            };
            let feedback_id = feedback_id.to_string();
            publisher
                .publish_feedback_responded(
                    &operation.org_id,
                    &operation.session_id,
                    &AnsweredFeedback {
                        task_id: &task_id,
                        feedback_id: &feedback_id,
                        responder,
                        response: &response,
                        comment: comment.as_deref(),
                    },
                )
                .await
                .map(Some)
        }
        InboundMessage::SessionMessaged { sender } => publisher
            .publish_session_messaged(
                &operation.org_id,
                &SessionMessage {
                    session_id: &operation.session_id,
                    operation_id: &operation.operation_id,
                    // The words, without the attribution line the delivery
                    // framed them with for typing.
                    message: ah_rest_api_contract::attributed_message_body(&operation.message),
                    sender,
                },
            )
            .await
            .map(Some),
        InboundMessage::ManagerCorrected => publisher
            .publish_manager_corrected(
                &operation.org_id,
                &ManagerCorrection {
                    session_id: &operation.session_id,
                    operation_id: &operation.operation_id,
                    message: &operation.message,
                },
            )
            .await
            .map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::SessionDeliveryState;

    fn operation(
        idempotency_key: serde_json::Value,
        completion: SessionDeliveryCompletion,
        state: SessionDeliveryState,
    ) -> SessionDeliveryOperation {
        SessionDeliveryOperation {
            operation_id: "op-1".to_string(),
            session_id: "ses_agent".to_string(),
            org_id: "org".to_string(),
            delivery_sequence: 1,
            source_kind: "direct".to_string(),
            source_id: None,
            message: "the text".to_string(),
            idempotency_key: idempotency_key.to_string(),
            enqueued_status: None,
            events: Vec::new(),
            completion,
            state,
            claim_owner: None,
            claim_deadline: None,
            attempt: 1,
            transport_acked_at: None,
            last_error: None,
            reconciliation_outcome: None,
            projection_completed_at: None,
            delivery_evidence: None,
            processed_at: None,
        }
    }

    fn feedback(responder_user_id: Option<&str>) -> SessionDeliveryCompletion {
        SessionDeliveryCompletion::Feedback {
            feedback_id: 41,
            response_json: "\"yes\"".to_string(),
            response_comment: None,
            responder_user_id: responder_user_id.map(str::to_string),
        }
    }

    /// Every recorded spelling of the Manager is a Manager delivery, and the
    /// spellings of a human, a peer and the host are not.
    #[test]
    #[serial_test::parallel(env)]
    fn the_sender_is_read_from_every_recorded_identity_shape() {
        let cases = [
            (
                serde_json::json!({"deliverer": "manager", "historyActor": "manager"}),
                DeliverySender::Manager,
            ),
            (
                serde_json::json!({"prompt": "x", "from": {"kind": "manager"}}),
                DeliverySender::Manager,
            ),
            (
                serde_json::json!({"deliverer": "human", "historyActor": "user"}),
                DeliverySender::Human,
            ),
            (serde_json::json!({"prompt": "x"}), DeliverySender::Human),
            (
                serde_json::json!({"deliverer": "system", "from": {"kind": "peer_agent"}, "historyActor": "user"}),
                DeliverySender::System,
            ),
        ];
        for (identity, expected) in cases {
            assert_eq!(
                delivery_sender(&operation(
                    identity.clone(),
                    SessionDeliveryCompletion::Direct,
                    SessionDeliveryState::Delivered,
                )),
                expected,
                "{identity}"
            );
        }
        let mut garbled = operation(
            serde_json::json!({}),
            SessionDeliveryCompletion::Direct,
            SessionDeliveryState::Delivered,
        );
        garbled.idempotency_key = "not json".to_string();
        assert_eq!(delivery_sender(&garbled), DeliverySender::Unknown);
    }

    /// Only a delivered feedback answer or a delivered Manager correction is
    /// a class-3 message; a human's prompt, a peer's message, a suggestion and
    /// anything not yet delivered are not.
    #[test]
    #[serial_test::parallel(env)]
    fn only_delivered_answers_and_manager_corrections_are_messages() {
        let manager = serde_json::json!({"deliverer": "manager", "historyActor": "manager"});
        let human = serde_json::json!({"deliverer": "human", "historyActor": "user"});
        assert_eq!(
            classify(&operation(
                manager.clone(),
                SessionDeliveryCompletion::Direct,
                SessionDeliveryState::Delivered
            )),
            Some(InboundMessage::ManagerCorrected)
        );
        assert_eq!(
            classify(&operation(
                manager.clone(),
                SessionDeliveryCompletion::Direct,
                SessionDeliveryState::InFlight
            )),
            None,
            "not yet delivered"
        );
        assert_eq!(
            classify(&operation(
                human.clone(),
                SessionDeliveryCompletion::Direct,
                SessionDeliveryState::Delivered
            )),
            None,
            "a human's own prompt is not a message addressed to the agent by someone waiting"
        );
        assert_eq!(
            classify(&operation(
                human.clone(),
                feedback(Some("alice")),
                SessionDeliveryState::Delivered
            )),
            Some(InboundMessage::FeedbackResponded {
                feedback_id: 41,
                responder: Responder::from_user_id(Some("alice")),
            })
        );
        assert_eq!(
            classify(&operation(
                manager,
                feedback(None),
                SessionDeliveryState::Delivered
            )),
            Some(InboundMessage::FeedbackResponded {
                feedback_id: 41,
                responder: Responder::ManagerAgent,
            }),
            "a Manager answer names the Manager"
        );
        assert_eq!(
            classify(&operation(
                human,
                feedback(None),
                SessionDeliveryState::Delivered
            )),
            Some(InboundMessage::FeedbackResponded {
                feedback_id: 41,
                responder: Responder::UnidentifiedHuman,
            })
        );
    }

    /// ANC-AREQ7: the channel carries another agent's or Agent Harbor's
    /// message, named by the role the hub vouches for. A human's prompt (the
    /// WebUI composer, an inbox reply, a chat channel), the Manager's
    /// correction, a suggestion and a feedback answer are not channel
    /// messages.
    #[test]
    #[serial_test::parallel(env)]
    fn the_channel_carries_agents_and_automations_and_no_human() {
        let direct = |identity: serde_json::Value| {
            operation(
                identity,
                SessionDeliveryCompletion::Direct,
                SessionDeliveryState::Delivered,
            )
        };
        let cases = [
            (
                serde_json::json!({"deliverer": "system", "from": {"kind": "peer_agent"}, "historyActor": "user"}),
                Some(MessageSender::Agent),
            ),
            (
                serde_json::json!({"prompt": "x", "from": {"kind": "agent"}}),
                Some(MessageSender::Agent),
            ),
            (
                serde_json::json!({"deliverer": "system", "historyActor": "system"}),
                Some(MessageSender::Automation),
            ),
            (serde_json::json!({"prompt": "x"}), None),
            (
                serde_json::json!({"prompt": "x", "from": {"kind": "channel_participant"}}),
                None,
            ),
            (
                serde_json::json!({"deliverer": "human", "historyActor": "user"}),
                None,
            ),
            (
                serde_json::json!({"deliverer": "manager", "historyActor": "manager"}),
                None,
            ),
            (serde_json::json!({}), None),
        ];
        for (identity, expected) in cases {
            assert_eq!(
                channel_sender(&direct(identity.clone())),
                expected,
                "{identity}"
            );
        }
        assert_eq!(
            channel_sender(&operation(
                serde_json::json!({"deliverer": "system"}),
                feedback(None),
                SessionDeliveryState::Delivered,
            )),
            None,
            "a feedback answer has its own kind"
        );
    }

    /// An operation delivered on the channel is `session.messaged`, once it
    /// is delivered; the same sender typed at the boundary publishes nothing
    /// (it reached the agent as a turn).
    #[test]
    #[serial_test::parallel(env)]
    fn a_channel_delivery_is_a_session_message() {
        let peer = serde_json::json!({"deliverer": "system", "from": {"kind": "peer_agent"}});
        let mut on_channel = operation(
            peer.clone(),
            SessionDeliveryCompletion::Direct,
            SessionDeliveryState::Delivered,
        );
        on_channel.delivery_evidence = Some(ah_local_db::DELIVERY_EVIDENCE_CHANNEL.to_string());
        assert_eq!(
            classify(&on_channel),
            Some(InboundMessage::SessionMessaged {
                sender: MessageSender::Agent
            })
        );
        on_channel.state = SessionDeliveryState::Acknowledged;
        assert_eq!(classify(&on_channel), None, "not yet delivered");

        let mut typed = operation(
            peer,
            SessionDeliveryCompletion::Direct,
            SessionDeliveryState::Delivered,
        );
        typed.delivery_evidence = Some(ah_local_db::DELIVERY_EVIDENCE_BOUNDARY.to_string());
        assert_eq!(classify(&typed), None);
    }
}
