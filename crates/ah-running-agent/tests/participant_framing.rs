// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M1** (Prompt-Engineering Conventions): the host injects
//! the multi-participant preamble lazily, announces joins/leaves, and delivers
//! every message to the agent under a host-generated attribution header /
//! envelope — wired into the real [`Session::deliver_as`] path.
//!
//! Only the agent process is mocked; the preamble injection, join/leave
//! announcements, per-message attribution rendering, and the recorded
//! [`SessionEvent::ContextInjection`] audit trail all run for real.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Public/Multi-Participant-Sessions.md
//! @spec specs/Public/Prompt-Engineering.md

use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{ContextInjectionTag, SessionEvent, SessionRoster};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, Participant, ParticipantKind, ParticipantState, ParticipantTrust, Session,
    SessionDeliverer, SessionLifecycleSink, SharedRunningAgent,
};

#[derive(Default, Clone)]
struct RecordingSink {
    events: Arc<Mutex<Vec<SessionEvent>>>,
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

fn owner(name: &str) -> Participant {
    Participant {
        participant_id: name.to_string(),
        kind: ParticipantKind::Owner,
        display_name: name.to_string(),
        ah_user_id: Some(name.to_string()),
        trust: ParticipantTrust::Trusted,
        origin: Default::default(),
    }
}

fn collaborator(name: &str) -> Participant {
    Participant {
        participant_id: name.to_string(),
        kind: ParticipantKind::Collaborator,
        display_name: name.to_string(),
        ah_user_id: Some(name.to_string()),
        trust: ParticipantTrust::Trusted,
        origin: Default::default(),
    }
}

async fn prompt_inputs(agent: &MockRunningAgent) -> Vec<String> {
    agent
        .recorded_inputs()
        .await
        .into_iter()
        .filter_map(|i| match i {
            AgentInput::Prompt(s) => Some(s),
            _ => None,
        })
        .collect()
}

fn injection_tags(events: &[SessionEvent]) -> Vec<ContextInjectionTag> {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ContextInjection(ev) => Some(ev.tag),
            _ => None,
        })
        .collect()
}

/// A joining participant's announcement is injected before their first delivered
/// message; a leaving participant emits a departure note.
/// (M1 verification: `test_participant_join_leave_announced_before_first_message`.)
#[tokio::test]
async fn test_participant_join_leave_announced_before_first_message() {
    let agent = Arc::new(MockRunningAgent::new("framing", vec![]));
    let sink = RecordingSink::default();
    let mut session = Session::live("framing", agent.clone() as SharedRunningAgent);
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    let alice = owner("Alice");
    let bob = collaborator("Bob");

    // The session opener (first participant) gets NO preamble and NO
    // self-announcement — a solo session does not pay for multi-party framing.
    session.deliver_as("kick off", alice.clone()).await.expect("owner delivery");
    let after_owner = prompt_inputs(&agent).await;
    assert_eq!(after_owner.len(), 1);
    assert!(
        !after_owner[0].contains("[participant joined]"),
        "the lone opener is not announced: {}",
        after_owner[0]
    );
    assert!(
        !after_owner[0].contains("multiple participants"),
        "no preamble for a solo session"
    );
    assert!(
        after_owner[0].starts_with("[from: Alice (owner)]"),
        "owner message framed with a header: {}",
        after_owner[0]
    );

    // The SECOND participant triggers the lazy preamble AND a join announcement,
    // both injected before Bob's first message body.
    session.deliver_as("hi from bob", bob.clone()).await.expect("bob delivery");
    let after_bob = prompt_inputs(&agent).await;
    assert_eq!(after_bob.len(), 2);
    let bob_delivery = &after_bob[1];

    // Note: the preamble deliberately contains illustrative `[from: …]` example
    // lines, so use the *last* occurrence (`rfind`) to locate Bob's real header
    // and the unique body text to anchor the message itself.
    let preamble_idx = bob_delivery.find("multiple participants").expect("preamble");
    let announce_idx = bob_delivery.find("[participant joined] Bob").expect("join announced");
    let header_idx = bob_delivery.rfind("[from: Bob (guest)]").expect("bob header");
    let body_idx = bob_delivery.find("hi from bob").expect("bob body");
    assert!(
        preamble_idx < announce_idx,
        "static framing (preamble) comes first: {bob_delivery}"
    );
    assert!(
        announce_idx < header_idx && header_idx < body_idx,
        "announcement precedes Bob's first message: {bob_delivery}"
    );

    // The audit trail records each injection, tagged, in order: preamble → join
    // announcement → attribution, all before Bob's message is routed.
    let tags = injection_tags(&sink.events());
    assert_eq!(
        tags,
        vec![
            // Owner's delivery recorded only its attribution.
            ContextInjectionTag::Attribution,
            // Bob's delivery: preamble first (static framing), then the join
            // announcement, then his attribution.
            ContextInjectionTag::Preamble,
            ContextInjectionTag::ParticipantJoined,
            ContextInjectionTag::Attribution,
        ],
        "injections are tagged and recorded in order"
    );

    // Bob leaves: a departure note is recorded into the session timeline.
    session.mark_participant_left(&bob);
    let leave = sink
        .events()
        .into_iter()
        .find_map(|e| match e {
            SessionEvent::ContextInjection(ev)
                if ev.tag == ContextInjectionTag::ParticipantLeft =>
            {
                Some(String::from_utf8(ev.text).unwrap())
            }
            _ => None,
        })
        .expect("a leave announcement is recorded");
    assert!(
        leave.contains("[participant left] Bob"),
        "departure note names the leaver: {leave}"
    );

    // The roster reflects Bob's departure.
    let roster = SessionRoster::from_events(&sink.events());
    assert_eq!(roster.get("Bob").unwrap().state, ParticipantState::Left);
}

/// With a mock agent, two participants' messages are received under distinct
/// attribution and the agent's context reflects both senders.
/// (M1 verification: `e2e_agent_distinguishes_two_human_participants`.)
#[tokio::test]
async fn e2e_agent_distinguishes_two_human_participants() {
    let agent = Arc::new(MockRunningAgent::new("two-humans", vec![]));
    let sink = RecordingSink::default();
    let mut session = Session::live("two-humans", agent.clone() as SharedRunningAgent);
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    let alice = owner("Alice");
    let bob = collaborator("Bob");

    session
        .deliver_as("please refactor the parser", alice.clone())
        .await
        .expect("alice delivery");
    session
        .deliver_as("and cover the empty-input case", bob.clone())
        .await
        .expect("bob delivery");

    let received = prompt_inputs(&agent).await;
    assert_eq!(received.len(), 2, "both messages reached the agent");

    // Alice's message is framed as the owner; Bob's as a guest — distinct
    // attribution the agent can read.
    let alice_msg = received
        .iter()
        .find(|m| m.contains("please refactor the parser"))
        .expect("alice's message delivered");
    let bob_msg = received
        .iter()
        .find(|m| m.contains("and cover the empty-input case"))
        .expect("bob's message delivered");

    assert!(
        alice_msg.contains("[from: Alice (owner)]"),
        "alice attributed as owner: {alice_msg}"
    );
    assert!(
        bob_msg.contains("[from: Bob (guest)]"),
        "bob attributed as guest: {bob_msg}"
    );
    assert!(
        !alice_msg.contains("[from: Bob"),
        "alice's message is not attributed to bob"
    );

    // The reconstructed roster shows both senders as distinct active
    // participants — the agent's context reflects both.
    let roster = SessionRoster::from_events(&sink.events());
    assert_eq!(roster.participants.len(), 2);
    assert_eq!(
        roster.get("Alice").unwrap().participant.deliverer(),
        SessionDeliverer::Human
    );
    assert_eq!(
        roster.get("Bob").unwrap().participant.kind,
        ParticipantKind::Collaborator
    );
    assert_eq!(roster.get("Alice").unwrap().state, ParticipantState::Active);
    assert_eq!(roster.get("Bob").unwrap().state, ParticipantState::Active);
}
