// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M8** end-to-end scenario verification:
//! `e2e_scenario_collab_driving_attributed_ordered`.
//!
//! A scenario grants a **drive** link (`shareCreate`), a collaborator opens it
//! (`participantJoin`), and the owner and collaborator interleave `userInputs`
//! (`as: alice` / `as: bob`); finally the owner downgrades the collaborator
//! (`participantControl`). The scenario is parsed by the real
//! `ah-scenario-format` library and driven through the real
//! [`Session::deliver_as`] path against a mock agent. The mock agent receives
//! each message in order, under distinct attribution (`[from: Bob (guest)]` for
//! the collaborator), and the reconstructed roster reflects the owner's
//! downgrade. Only the agent process is mocked; the participant model,
//! attributed ordered delivery, and roster reconstruction all run for real.
//!
//! This reuses the M0 (`userInputs { as }`) and M7 (`shareCreate`,
//! `participantJoin`, `participantControl`) scenario events — no new event types.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Public/Session-Sharing.md
//! @spec specs/Public/Scenario-Format.md

use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{ParticipantState, SessionEvent, SessionRoster};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    AgentInput, Participant, ParticipantKind, ParticipantTransition, ParticipantTrust, Session,
    SessionLifecycleSink, SharedRunningAgent,
};
use ah_scenario_format::{
    InputContent, ParticipantControlAction, Scenario, ScenarioParticipant, ShareGrantMode,
    TimelineEvent,
};

const SCENARIO: &str = r#"
name: collab-driving-attributed
participants:
  - id: alice
    kind: owner
    displayName: Alice
  - id: bob
    kind: collaborator
    displayName: Bob
    ahUserId: ah_user_bob
timeline:
  - shareCreate:
      as: alice
      mode: drive
      scope: org_members
      id: drive1
  - participantJoin:
      as: bob
      via: drive1
  - userInputs:
      - relativeTime: 0
        input: "kick off the parser refactor"
        as: alice
  - userInputs:
      - relativeTime: 10
        input: "please also cover the empty-input case"
        as: bob
  - userInputs:
      - relativeTime: 20
        input: "then run the tests"
        as: alice
  - participantControl:
      as: alice
      participant: bob
      action: downgrade
      toMode: view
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

fn to_participant(p: &ScenarioParticipant) -> Participant {
    let kind = p
        .kind
        .as_deref()
        .and_then(ParticipantKind::from_wire)
        .unwrap_or(ParticipantKind::Owner);
    Participant {
        participant_id: p.id.clone(),
        kind,
        display_name: p.display_name.clone().unwrap_or_else(|| p.id.clone()),
        ah_user_id: p.ah_user_id.clone(),
        trust: kind.default_trust(),
        origin: Default::default(),
    }
}

#[tokio::test]
async fn e2e_scenario_collab_driving_attributed_ordered() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    let find = |id: &str| {
        scenario
            .participants
            .iter()
            .find(|p| p.id == id)
            .map(to_participant)
            .unwrap_or_else(|| panic!("participant {id} declared"))
    };

    // A live session backed by a mock agent, recording lifecycle events.
    let agent = Arc::new(MockRunningAgent::new("collab-session", vec![]));
    let sink = RecordingSink::default();
    let mut session = Session::live("collab-session", agent.clone() as SharedRunningAgent);
    session.set_lifecycle_sink(Arc::new(sink.clone()));

    // Drive the timeline. `shareCreate` grants a drive link; `participantJoin`
    // is the collaborator opening it; `userInputs { as }` are ordered attributed
    // deliveries; `participantControl` is the owner's downgrade.
    let mut delivered: Vec<(String, String)> = Vec::new();
    let mut drive_granted = false;
    let mut downgrade: Option<Participant> = None;

    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::ShareCreate { share_create } => {
                assert_eq!(
                    share_create.mode,
                    ShareGrantMode::Drive,
                    "the scenario grants a drive link"
                );
                drive_granted = true;
            }
            TimelineEvent::ParticipantJoin { participant_join } => {
                assert!(drive_granted, "join opens through the drive grant");
                assert_eq!(participant_join.via.as_deref(), Some("drive1"));
            }
            TimelineEvent::UserInputs { user_inputs } => {
                for entry in user_inputs {
                    let actor = entry.as_actor.clone().expect("`as:` actor");
                    let participant = find(&actor);
                    let message = match &entry.input {
                        InputContent::Text(t) => t.clone(),
                        InputContent::Rich(_) => String::new(),
                    };
                    session.deliver_as(&message, participant).await.expect("attributed delivery");
                    delivered.push((actor, message));
                }
            }
            TimelineEvent::ParticipantControl {
                participant_control,
            } => {
                assert_eq!(
                    participant_control.action,
                    ParticipantControlAction::Downgrade
                );
                let mut target = find(&participant_control.participant);
                target.trust = ParticipantTrust::Untrusted;
                downgrade = Some(target);
            }
            _ => {}
        }
    }

    // The mock agent received all three messages in order, each framed with its
    // sender's attribution.
    let received: Vec<String> = agent
        .recorded_inputs()
        .await
        .iter()
        .filter_map(|i| match i {
            AgentInput::Prompt(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        received.len(),
        3,
        "three ordered deliveries; got {received:?}"
    );
    assert!(
        received[0].contains("parser refactor"),
        "owner first: {}",
        received[0]
    );
    assert!(
        received[1].contains("[from: Bob (guest)]") && received[1].contains("empty-input"),
        "collaborator second, attributed [from: Bob (guest)]: {}",
        received[1]
    );
    assert!(
        received[2].contains("run the tests"),
        "owner third: {}",
        received[2]
    );
    // The owner's messages are attributed too.
    assert!(received[0].contains("(owner)") && received[2].contains("(owner)"));

    // Apply the owner's downgrade to the durable stream (M7: re-emit the
    // participant Untrusted, still Active) and reconstruct the roster.
    let mut recorded = sink.events();
    let downgraded = downgrade.expect("scenario downgrades bob");
    recorded.push(SessionEvent::participant(
        &downgraded,
        ParticipantTransition::Active,
        1_000,
    ));

    let roster = SessionRoster::from_events(&recorded);
    assert_eq!(roster.participants.len(), 2, "alice + bob on the roster");
    let bob = roster.get("bob").expect("bob on roster");
    assert_eq!(
        bob.participant.trust,
        ParticipantTrust::Untrusted,
        "the owner's downgrade removed bob's drive capability (trust → untrusted)"
    );
    assert_eq!(
        bob.state,
        ParticipantState::Active,
        "a downgraded driver stays on the roster"
    );

    // The scenario's `assert.delivered` is satisfied by the real deliveries.
    for tagged in &scenario.timeline {
        if let TimelineEvent::Assert { assert } = &tagged.event {
            if let Some(d) = &assert.delivered {
                assert!(
                    delivered.iter().any(|(actor, msg)| actor == &d.from
                        && d.contains.as_deref().is_none_or(|n| msg.contains(n))),
                    "assert.delivered {{ from: {}, contains: {:?} }} unmet by {:?}",
                    d.from,
                    d.contains,
                    delivered
                );
            }
        }
    }
}
