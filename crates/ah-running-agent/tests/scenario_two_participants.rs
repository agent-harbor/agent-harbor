// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-Participant-Sessions **M0** end-to-end scenario verification:
//! `e2e_scenario_two_participants_attributed_delivery`.
//!
//! A scenario declaring two participants and delivering `userInputs` as each is
//! parsed by the real `ah-scenario-format` library and driven through the real
//! [`Session::deliver_as`] path against a mock agent. The mock agent receives
//! both messages, each under distinct attribution, and the `assert.delivered`
//! check is evaluated against the actual attributed deliveries and the
//! reconstructed roster. Only the agent process is mocked; the participant
//! model, attributed delivery, and roster reconstruction all run for real.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Public/Multi-Participant-Sessions.md
//! @spec specs/Public/Scenario-Format.md

use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{SessionEvent, SessionRoster};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, Participant, ParticipantKind, ParticipantTrust, Session, SessionLifecycleSink,
    SharedRunningAgent,
};
use ah_scenario_format::{InputContent, Scenario, ScenarioParticipant, TimelineEvent};

const SCENARIO: &str = r#"
name: two-participants-attributed
participants:
  - id: alice
    kind: owner
    displayName: Alice
  - id: bob
    kind: collaborator
    displayName: Bob
    ahUserId: ah_user_bob
timeline:
  - userInputs:
      - relativeTime: 0
        input: "kick off the parser refactor"
        as: alice
  - userInputs:
      - relativeTime: 10
        input: "please also cover the empty-input case"
        as: bob
  - assert:
      delivered:
        from: bob
        contains: empty-input
"#;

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

/// Map a declared scenario participant to a domain [`Participant`].
fn to_participant(p: &ScenarioParticipant) -> Participant {
    let kind = p
        .kind
        .as_deref()
        .and_then(ParticipantKind::from_wire)
        .unwrap_or(ParticipantKind::Owner);
    let trust = match p.trust.as_deref() {
        Some("untrusted") => ParticipantTrust::Untrusted,
        Some("trusted") => ParticipantTrust::Trusted,
        _ => kind.default_trust(),
    };
    Participant {
        participant_id: p.id.clone(),
        kind,
        display_name: p.display_name.clone().unwrap_or_else(|| p.id.clone()),
        ah_user_id: p.ah_user_id.clone(),
        trust,
        origin: Default::default(),
    }
}

#[tokio::test]
async fn e2e_scenario_two_participants_attributed_delivery() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    assert_eq!(scenario.participants.len(), 2, "two declared participants");

    // Build the live session backed by a mock agent.
    let agent = Arc::new(MockRunningAgent::new("scenario-session", vec![]));
    let sink = RecordingSink::default();
    let mut session = Session::live("scenario-session", agent.clone() as SharedRunningAgent);
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    // Drive the scenario timeline: each `userInputs` event is delivered `as:`
    // its declared actor through the real attributed-delivery path. Record the
    // attributed (participant, message) pairs actually driven.
    let mut delivered: Vec<(String, String)> = Vec::new();
    for tagged in &scenario.timeline {
        if let TimelineEvent::UserInputs { user_inputs } = &tagged.event {
            for entry in user_inputs {
                let actor_id = entry.as_actor.clone().expect("input declares an `as:` actor");
                let declared = scenario
                    .participants
                    .iter()
                    .find(|p| p.id == actor_id)
                    .expect("`as:` actor is in the participants roster");
                let participant = to_participant(declared);
                let message = match &entry.input {
                    InputContent::Text(t) => t.clone(),
                    InputContent::Rich(_) => String::new(),
                };
                session.deliver_as(&message, participant).await.expect("attributed delivery");
                delivered.push((actor_id, message));
            }
        }
    }

    // The mock agent received BOTH messages (real delivery, in order).
    let received = agent.recorded_inputs().await;
    let received_texts: Vec<String> = received
        .iter()
        .filter_map(|i| match i {
            AgentInput::Prompt(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(received_texts.len(), 2, "mock agent received both messages");
    assert!(received_texts.iter().any(|m| m.contains("parser refactor")));
    assert!(received_texts.iter().any(|m| m.contains("empty-input")));

    // The reconstructed roster shows BOTH participants under distinct
    // attribution (each joined on their first attributed delivery).
    let roster = SessionRoster::from_events(&sink.events());
    assert_eq!(roster.participants.len(), 2, "alice + bob on the roster");
    let alice = roster.get("alice").expect("alice on roster");
    let bob = roster.get("bob").expect("bob on roster");
    assert_eq!(alice.participant.kind, ParticipantKind::Owner);
    assert_eq!(bob.participant.kind, ParticipantKind::Collaborator);
    assert_eq!(bob.participant.ah_user_id.as_deref(), Some("ah_user_bob"));

    // Evaluate the scenario's `assert.delivered` against the attributed
    // deliveries actually driven through Session::deliver_as.
    for tagged in &scenario.timeline {
        if let TimelineEvent::Assert { assert } = &tagged.event {
            if let Some(d) = &assert.delivered {
                let matched = delivered.iter().any(|(actor, msg)| {
                    actor == &d.from
                        && d.contains.as_deref().is_none_or(|needle| msg.contains(needle))
                });
                assert!(
                    matched,
                    "assert.delivered {{ from: {}, contains: {:?} }} not satisfied by {:?}",
                    d.from, d.contains, delivered
                );
            }
        }
    }

    // Cross-check attribution is distinct: alice's and bob's messages differ.
    assert_eq!(delivered[0].0, "alice");
    assert_eq!(delivered[1].0, "bob");
    assert_ne!(delivered[0].1, delivered[1].1);
}
