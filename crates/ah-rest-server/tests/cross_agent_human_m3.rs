// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**) human-recipient
//! verification: `test_message_to_human_routes_via_notification_and_reply_returns`.
//!
//! A policy-permitted message to a person is delivered via **Notification
//! Routing** — the bridge builds the real `NewNotification` publish request and
//! it is dispatched through a real `ah-notification-routing` `Sink` (the SMS sink
//! backed by a test transport) — and the person's reply returns to the sender as
//! an attributed `ChannelParticipant` through the real `Session::deliver_as`
//! path. Only the human (and the SMS transport) are doubled; the notification
//! model + sink surface, the reply→participant mapping, and the attributed
//! delivery all run for real.
//!
//! @tag session-sharing
//! @tag cross-agent-messaging
//! @spec specs/Cross-Agent-Messaging.md
//! @spec specs/Notification-Routing.md

use std::sync::{Arc, Mutex};

use ah_notification_routing::model::{
    ContentFormat, Delivery, DeliveryId, DeliveryState, Notification, NotificationId,
    NotificationPayload, NotificationRecipient, NotificationState,
};
use ah_notification_routing::sink::Sink;
use ah_notification_routing::sinks::sms::{SmsSink, TestSmsProvider};
use ah_rest_api_contract::cross_agent_messaging::{Directory, OrgMember, parse_recipient};
use ah_rest_api_contract::{ParticipantKind, ParticipantTrust, SessionEvent, SessionRoster};
use ah_rest_server::cross_agent_human::{human_message_request, human_reply_participant};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{AgentInput, Session, SessionLifecycleSink, SharedRunningAgent};

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<SessionEvent>>,
}
impl RecordingSink {
    fn events(&self) -> Vec<SessionEvent> {
        self.events.lock().unwrap().clone()
    }
}
impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, _session_id: &str, event: SessionEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn persist_status(&self, _session_id: &str, _status: ah_rest_api_contract::SessionStatus) {}
}

fn prompt_texts(inputs: &[AgentInput]) -> Vec<String> {
    inputs
        .iter()
        .filter_map(|i| match i {
            AgentInput::Prompt(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn test_message_to_human_routes_via_notification_and_reply_returns() {
    // Directory: Dana, the SRE, reachable on Slack.
    let directory = Directory {
        org_members: vec![OrgMember {
            ah_user_id: "u-dana".to_string(),
            display_name: "Dana".to_string(),
            roles: vec!["sre".to_string()],
            responsibilities: vec![],
            channel: Some("slack".to_string()),
            reachable: true,
        }],
        ..Directory::default()
    };
    let resolved = directory.resolve(&parse_recipient("role:sre").unwrap());
    assert_eq!(resolved.len(), 1);
    let dana = &resolved[0];
    assert!(dana.is_human());

    // The bridge builds the REAL Notification-Routing publish request targeting
    // Dana by her org role, carrying the agent's message and a correlation id.
    let correlation = "xam-human-1";
    let mut request = human_message_request(
        "impl-session",
        "Implementation Agent",
        dana,
        "the staging deploy is failing — should I roll back?",
        correlation,
    )
    .expect("a human recipient yields a notification request");
    assert!(matches!(
        request.recipient,
        NotificationRecipient::Role { ref role, .. } if role == "sre"
    ));
    assert_eq!(request.correlation_id.as_deref(), Some(correlation));
    assert!(
        request.expect_response,
        "an --await human message expects a response"
    );

    // Provide the destination number so the SMS sink can route the request, then
    // dispatch it through a REAL notification-routing Sink (SMS + test transport).
    if let serde_json::Value::Object(map) = &mut request.payload.extras {
        map.insert("sms_to".to_string(), serde_json::json!("+15550001111"));
    }
    let provider = Arc::new(TestSmsProvider::new("test-sms"));
    let sink = SmsSink::new(provider.clone());
    // Materialize the router's Notification record from the publish request (in
    // production the DB-backed router does this) and deliver it through the sink.
    let notif = Notification {
        id: NotificationId::new_v4(),
        org_id: "default".to_string(),
        recipient: request.recipient.clone(),
        kind: request.kind,
        urgency: request.urgency,
        source: request.source.clone(),
        trust: ah_notification_routing::model::Trust::External,
        payload: NotificationPayload {
            title: request.payload.title.clone(),
            body: request.payload.body.clone(),
            body_format: ContentFormat::Text,
            attachments: vec![],
            extras: request.payload.extras.clone(),
        },
        expect_response: request.expect_response,
        response_schema: None,
        state: NotificationState::Delivering,
        created_at: chrono::Utc::now(),
        expires_at: None,
        completed_at: None,
        correlation_id: request.correlation_id.clone(),
        idempotency_key: None,
    };
    let delivery = Delivery {
        id: DeliveryId::new_v4(),
        notification_id: notif.id,
        sink_id: "sms".to_string(),
        state: DeliveryState::Delivering,
        attempts: 0,
        last_attempt_at: None,
        last_error: None,
        external_ref: None,
        delivered_at: None,
        responded_at: None,
        response_payload: None,
    };
    sink.deliver(&notif, &delivery, &serde_json::Value::Null)
        .await
        .expect("notification routed to Dana via the SMS sink");

    // The message really went out on Dana's channel (routed via Notification
    // Routing), carrying the agent's request.
    let sent = provider.calls();
    assert_eq!(sent.len(), 1, "one message routed to the human");
    assert_eq!(sent[0].0, "+15550001111");
    assert!(
        sent[0].1.contains("staging deploy is failing"),
        "the routed message carries the agent's request: {}",
        sent[0].1
    );

    // Dana replies. The reply returns into the requesting session as an
    // attributed ChannelParticipant via the real Session::deliver_as path.
    let requester_agent = Arc::new(MockRunningAgent::new("impl-session", vec![]));
    let requester_sink = Arc::new(RecordingSink::default());
    let mut requester = Session::live(
        "impl-session",
        requester_agent.clone() as SharedRunningAgent,
    );
    requester.set_lifecycle_sink(requester_sink.clone());

    let reply_body = "yes, roll back to v1.4 and page me if it recurs";
    let reply_participant = human_reply_participant(dana, reply_body);
    assert_eq!(reply_participant.kind, ParticipantKind::ChannelParticipant);
    assert_eq!(reply_participant.trust, ParticipantTrust::Trusted);
    requester
        .deliver_as(reply_body, reply_participant)
        .await
        .expect("reply returns into the requesting session");

    // The requesting agent received Dana's reply, attributed to her as a channel
    // participant.
    let received = prompt_texts(&requester_agent.recorded_inputs().await);
    assert!(
        received
            .iter()
            .any(|m| m.contains("[from: Dana (channel)]") && m.contains("roll back to v1.4")),
        "requester received the attributed human reply: {received:?}"
    );

    // The roster shows Dana as a ChannelParticipant on the requesting session.
    let roster = SessionRoster::from_events(&requester_sink.events());
    let dana_entry = roster.get("u-dana").expect("Dana on the requester roster");
    assert_eq!(
        dana_entry.participant.kind,
        ParticipantKind::ChannelParticipant
    );
    assert_eq!(
        dana_entry.participant.origin.channel.as_deref(),
        Some("slack")
    );
}
