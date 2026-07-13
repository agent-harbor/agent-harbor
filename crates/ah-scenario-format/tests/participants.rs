// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-Participant-Sessions **M0** scenario-format parsing: the top-level
//! `participants` roster, the optional `as:` actor on `userInputs`, and the
//! `assert.delivered` assertion. These parse tests pin the wire surface the
//! harness drives through `Session::deliver(from:)`.
//!
//! @tag session-sharing
//! @tag scenario-format
//! @spec specs/Public/Scenario-Format.md

use ah_scenario_format::{Scenario, TimelineEvent};

const SCENARIO: &str = r#"
name: two-participants
participants:
  - id: alice
    kind: owner
    displayName: Alice
  - id: bob
    kind: collaborator
    displayName: Bob
    trust: trusted
    ahUserId: ah_user_bob
timeline:
  - userInputs:
      - relativeTime: 0
        input: "kick off the task"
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

#[test]
fn parses_participant_roster_and_as_actor_and_delivered_assertion() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");

    // Top-level participant roster.
    assert_eq!(scenario.participants.len(), 2);
    assert_eq!(scenario.participants[0].id, "alice");
    assert_eq!(scenario.participants[0].kind.as_deref(), Some("owner"));
    assert_eq!(scenario.participants[1].id, "bob");
    assert_eq!(
        scenario.participants[1].kind.as_deref(),
        Some("collaborator")
    );
    assert_eq!(
        scenario.participants[1].ah_user_id.as_deref(),
        Some("ah_user_bob")
    );

    // Each userInputs event carries its `as:` actor.
    let actors: Vec<Option<String>> = scenario
        .timeline
        .iter()
        .filter_map(|t| match &t.event {
            TimelineEvent::UserInputs { user_inputs } => Some(user_inputs[0].as_actor.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        actors,
        vec![Some("alice".to_string()), Some("bob".to_string())]
    );

    // The assert.delivered assertion parses with its `from` + `contains`.
    let delivered = scenario
        .timeline
        .iter()
        .find_map(|t| match &t.event {
            TimelineEvent::Assert { assert } => assert.delivered.clone(),
            _ => None,
        })
        .expect("assert.delivered present");
    assert_eq!(delivered.from, "bob");
    assert_eq!(delivered.contains.as_deref(), Some("empty-input"));
}

/// A scenario with no `participants` and no `as:` still parses (back-compatible)
/// with an empty roster and `None` actors.
#[test]
fn scenario_without_participants_is_back_compatible() {
    let yaml = r#"
name: solo
timeline:
  - userInputs:
      - relativeTime: 0
        input: "hello"
"#;
    let scenario: Scenario = serde_yaml::from_str(yaml).expect("parses");
    assert!(scenario.participants.is_empty());
    let TimelineEvent::UserInputs { user_inputs } = &scenario.timeline[0].event else {
        panic!("expected userInputs");
    };
    assert!(user_inputs[0].as_actor.is_none());
}
