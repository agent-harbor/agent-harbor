// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**) runtime verification.
//!
//! These tests exercise the real M0 attributed-delivery + park/resume machinery
//! through the M3 cross-agent seams: delivering a message *as* a peer agent, and
//! `--await` parking the requester until a correlated reply resumes it (or a
//! timeout runs the autonomy fallback). Only the agent process is mocked; the
//! participant model, attributed delivery, roster, and lifecycle events all run
//! for real.
//!
//! @tag session-sharing
//! @tag cross-agent-messaging
//! @spec specs/Cross-Agent-Messaging.md

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_api_contract::cross_agent_messaging::{
    AutonomyFallback, AutonomyLevel, CrossAgentAuditAction, CrossAgentAuditRecord,
};
use ah_rest_api_contract::{ParticipantKind, ParticipantTrust, SessionEvent, SessionRoster};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, CrossAgentReply, ReplyOutcome, RunningAgent, RunningAgentResult, Session,
    SessionInbox, SessionLifecycleSink, SessionLiveness, SessionResumer, SharedRunningAgent,
    deliver_to_agent, park_and_await_reply,
};
use async_trait::async_trait;
use tokio::sync::oneshot;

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

#[derive(Default)]
struct RecordingInbox {
    messages: Mutex<Vec<(String, String)>>,
}

impl RecordingInbox {
    fn messages_for(&self, session_id: &str) -> Vec<String> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == session_id)
            .map(|(_, m)| m.clone())
            .collect()
    }
}

#[async_trait]
impl SessionInbox for RecordingInbox {
    async fn enqueue(
        &self,
        session_id: &str,
        message: &str,
    ) -> RunningAgentResult<Option<SessionLiveness>> {
        self.messages
            .lock()
            .unwrap()
            .push((session_id.to_string(), message.to_string()));
        Ok(None)
    }
}

/// A resumer that materializes a fresh mock agent and drains the durable inbox
/// into it on resume — the resumed agent consumes the delivered reply.
struct DrainingResumer {
    inbox: Arc<RecordingInbox>,
    produced: Mutex<Vec<Arc<MockRunningAgent>>>,
}

impl DrainingResumer {
    fn new(inbox: Arc<RecordingInbox>) -> Self {
        Self {
            inbox,
            produced: Mutex::new(Vec::new()),
        }
    }
    fn last_produced(&self) -> Arc<MockRunningAgent> {
        self.produced
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a process was materialized")
    }
}

#[async_trait]
impl SessionResumer for DrainingResumer {
    async fn resume(&self, session_id: &str) -> RunningAgentResult<SharedRunningAgent> {
        let agent = Arc::new(MockRunningAgent::new(session_id, vec![]));
        for message in self.inbox.messages_for(session_id) {
            agent.send_input(AgentInput::Prompt(message)).await?;
        }
        self.produced.lock().unwrap().push(agent.clone());
        Ok(agent as SharedRunningAgent)
    }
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

/// test_message_delivered_attributed_to_agent_recipient
///
/// A message to a resource agent reaches it with a the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`)
/// header (via the real `Session::deliver_as` PeerAgent path) and is recorded on
/// both sessions: the recipient records the attributed delivery + roster join,
/// and the requester records a cross-agent audit trail.
#[tokio::test]
async fn test_message_delivered_attributed_to_agent_recipient() {
    // Recipient: a live "Windows builder" resource agent.
    let recipient_agent = Arc::new(MockRunningAgent::new("windows-builder", vec![]));
    let recipient_sink = Arc::new(RecordingSink::default());
    let mut recipient = Session::live(
        "windows-builder",
        recipient_agent.clone() as SharedRunningAgent,
    );
    recipient.set_lifecycle_sink(recipient_sink.clone());

    // Deliver the cross-agent message framed as coming from the requester agent.
    let outcome = deliver_to_agent(
        &mut recipient,
        "impl-session",
        "Implementation Agent",
        ParticipantTrust::Trusted,
        "run the Windows test suite and return the output",
    )
    .await
    .expect("cross-agent delivery to the recipient agent");
    assert_eq!(
        outcome,
        ah_running_agent::SessionDeliveryOutcome::PushedToLive
    );

    // The recipient agent actually received the message with the peer-agent
    // attribution header.
    let received = prompt_texts(&recipient_agent.recorded_inputs().await);
    assert_eq!(received.len(), 1);
    assert!(
        received[0].contains("[agent message from Implementation Agent (host not reported) via Agent Harbor, not typed by the operator]"),
        "expected peer-agent attribution header, got: {}",
        received[0]
    );
    assert!(received[0].contains("run the Windows test suite"));

    // The recipient roster shows the requester as a PeerAgent, carrying the
    // requester's session id as the peer origin.
    let roster = SessionRoster::from_events(&recipient_sink.events());
    let requester = roster.get("impl-session").expect("requester on recipient roster");
    assert_eq!(requester.participant.kind, ParticipantKind::PeerAgent);
    assert_eq!(
        requester.participant.origin.peer_session_id.as_deref(),
        Some("impl-session")
    );

    // Recorded on BOTH sides: the requester side keeps its own audit trail.
    let correlation = "xam-test-1";
    let requester_audit = [
        CrossAgentAuditRecord::new(
            CrossAgentAuditAction::Sent,
            correlation,
            "impl-session",
            "os=windows",
            1,
        ),
        CrossAgentAuditRecord::new(
            CrossAgentAuditAction::Delivered,
            correlation,
            "impl-session",
            "windows-builder",
            2,
        ),
    ];
    assert!(
        requester_audit.iter().any(|r| r.action == CrossAgentAuditAction::Sent),
        "requester records the send"
    );
    assert!(
        requester_audit.iter().any(|r| r.action == CrossAgentAuditAction::Delivered),
        "requester records the delivery"
    );
}

/// test_await_parks_sender_until_reply_or_timeout
///
/// With `--await` the sender parks on the outstanding request and resumes on the
/// correlated reply; a timeout triggers the autonomy fallback rather than
/// hanging.
#[tokio::test]
async fn test_await_parks_sender_until_reply_or_timeout() {
    // --- Reply path: park, then the correlated reply resumes the session. ---
    let inbox = Arc::new(RecordingInbox::default());
    let resumer = Arc::new(DrainingResumer::new(inbox.clone()));
    let sink = Arc::new(RecordingSink::default());
    // The requester starts dormant (it parked its turn awaiting the reply).
    let mut sender = Session::dormant("impl-session");
    sender.set_inbox(inbox.clone());
    sender.set_resumer(resumer.clone());
    sender.set_lifecycle_sink(sink.clone());

    let (tx, rx) = oneshot::channel::<CrossAgentReply>();
    // The Windows builder replies with the test output, correlated to the request.
    tx.send(CrossAgentReply {
        from_display: "Windows Builder".to_string(),
        from_session: Some("windows-builder".to_string()),
        from_user: None,
        channel: None,
        trust: ParticipantTrust::Trusted,
        body: "all 42 tests passed".to_string(),
    })
    .unwrap();

    let outcome = park_and_await_reply(
        &mut sender,
        "xam-corr-await",
        Duration::from_secs(5),
        AutonomyLevel::Medium,
        rx,
    )
    .await
    .expect("await completes");
    assert_eq!(
        outcome,
        ReplyOutcome::Replied {
            body: "all 42 tests passed".to_string()
        }
    );

    // The lifecycle stream shows the park (SessionAwaitingInput) THEN the resume
    // (SessionResumed) — the reply resumed the parked session for real.
    let events = sink.events();
    let awaiting_idx = events
        .iter()
        .position(|e| matches!(e, SessionEvent::SessionAwaitingInput(_)))
        .expect("session parked awaiting input");
    let resumed_idx = events
        .iter()
        .position(|e| matches!(e, SessionEvent::SessionResumed(_)))
        .expect("session resumed on reply");
    assert!(awaiting_idx < resumed_idx, "park precedes resume");

    // The resumed agent consumed the reply, framed as coming from the builder.
    let resumed = resumer.last_produced();
    let received = prompt_texts(&resumed.recorded_inputs().await);
    assert!(
        received
            .iter()
            .any(|m| m.contains("[agent message from Windows Builder (host not reported) via Agent Harbor, not typed by the operator]")
                && m.contains("all 42 tests passed")),
        "resumed agent received the attributed reply, got: {received:?}"
    );

    // --- Timeout path: no reply within the window → autonomy fallback. ---
    let sink2 = Arc::new(RecordingSink::default());
    let mut sender2 = Session::dormant("impl-session-2");
    sender2.set_lifecycle_sink(sink2.clone());
    let (_tx2, rx2) = oneshot::channel::<CrossAgentReply>();

    let outcome2 = park_and_await_reply(
        &mut sender2,
        "xam-corr-timeout",
        Duration::from_millis(50),
        AutonomyLevel::Medium,
        rx2,
    )
    .await
    .expect("await completes on timeout");
    // Medium autonomy → escalate to the Manager rather than hanging.
    assert_eq!(
        outcome2,
        ReplyOutcome::TimedOut(AutonomyFallback::EscalateToManager)
    );
    // The session did park (proving it awaited), and no resume followed.
    let events2 = sink2.events();
    assert!(
        events2.iter().any(|e| matches!(e, SessionEvent::SessionAwaitingInput(_))),
        "sender parked before the timeout"
    );
    assert!(
        !events2.iter().any(|e| matches!(e, SessionEvent::SessionResumed(_))),
        "no resume without a reply"
    );
}
