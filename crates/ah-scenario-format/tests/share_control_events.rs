// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Share Control (Session-Sharing **M7**) scenario-format parsing: the
//! `shareCreate` / `shareRevoke` / `participantJoin` / `participantControl`
//! timeline events and the `assert.roster` / `assert.audit` assertions. These
//! parse tests pin the wire surface the share harness drives through the real
//! REST share/participant endpoints and audit trail.
//!
//! @tag session-sharing
//! @tag scenario-format
//! @spec specs/Public/Scenario-Format.md

use ah_scenario_format::{
    ParticipantControlAction, Scenario, ShareGrantMode, ShareGrantScope, TimelineEvent,
};

const SCENARIO: &str = r#"
name: share-control
participants:
  - id: owner
    kind: owner
    displayName: Owner
  - id: bob
    kind: collaborator
    grant: drive
    displayName: Bob
timeline:
  - shareCreate:
      as: owner
      mode: drive
      scope: anyone_with_link
      ttl: 24h
      id: share-1
  - participantJoin:
      as: bob
      via: share-1
  - assert:
      roster:
        - id: bob
          kind: collaborator
          state: active
          grant: drive
      audit:
        - action: mint
          actor: owner
          grant: share-1
  - participantControl:
      as: owner
      participant: bob
      action: downgrade
      toMode: view
  - shareRevoke:
      as: owner
      grant: share-1
  - assert:
      audit:
        - action: revoke
          grant: share-1
"#;

#[test]
fn parses_share_control_events_and_assertions() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");
    assert_eq!(scenario.participants.len(), 2);

    let mut creates = Vec::new();
    let mut revokes = Vec::new();
    let mut joins = Vec::new();
    let mut controls = Vec::new();
    let mut rosters = Vec::new();
    let mut audits = Vec::new();
    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::ShareCreate { share_create } => creates.push(share_create.clone()),
            TimelineEvent::ShareRevoke { share_revoke } => revokes.push(share_revoke.clone()),
            TimelineEvent::ParticipantJoin { participant_join } => {
                joins.push(participant_join.clone())
            }
            TimelineEvent::ParticipantControl {
                participant_control,
            } => controls.push(participant_control.clone()),
            TimelineEvent::Assert { assert } => {
                if let Some(r) = &assert.roster {
                    rosters.push(r.clone());
                }
                if let Some(a) = &assert.audit {
                    audits.push(a.clone());
                }
            }
            _ => {}
        }
    }

    assert_eq!(creates.len(), 1, "one shareCreate");
    let create = &creates[0];
    assert_eq!(create.as_actor.as_deref(), Some("owner"));
    assert_eq!(create.mode, ShareGrantMode::Drive);
    assert_eq!(create.scope, ShareGrantScope::AnyoneWithLink);
    assert_eq!(create.ttl.as_deref(), Some("24h"));
    assert_eq!(create.id.as_deref(), Some("share-1"));

    assert_eq!(joins.len(), 1, "one participantJoin");
    assert_eq!(joins[0].as_actor.as_deref(), Some("bob"));
    assert_eq!(joins[0].via.as_deref(), Some("share-1"));

    assert_eq!(controls.len(), 1, "one participantControl");
    let control = &controls[0];
    assert_eq!(control.participant, "bob");
    assert_eq!(control.action, ParticipantControlAction::Downgrade);
    assert_eq!(control.to_mode, Some(ShareGrantMode::View));

    assert_eq!(revokes.len(), 1, "one shareRevoke");
    assert_eq!(revokes[0].grant, "share-1");

    // Two assert blocks: the first carries roster + one audit, the second a
    // second audit.
    let first_roster = &rosters[0];
    assert_eq!(first_roster.len(), 1);
    assert_eq!(first_roster[0].id, "bob");
    assert_eq!(first_roster[0].kind.as_deref(), Some("collaborator"));
    assert_eq!(first_roster[0].state.as_deref(), Some("active"));
    assert_eq!(first_roster[0].grant, Some(ShareGrantMode::Drive));

    assert_eq!(audits.len(), 2, "two assert.audit blocks");
    assert_eq!(audits[0][0].action, "mint");
    assert_eq!(audits[0][0].actor.as_deref(), Some("owner"));
    assert_eq!(audits[1][0].action, "revoke");
    assert_eq!(audits[1][0].grant.as_deref(), Some("share-1"));
}

#[test]
fn share_create_defaults_to_view_org_members() {
    // Omitting mode/scope defaults to the safest grant: view / org_members.
    let yaml = r#"
name: share-defaults
timeline:
  - shareCreate:
      id: s1
"#;
    let scenario: Scenario = serde_yaml::from_str(yaml).expect("scenario parses");
    let create = scenario.timeline.iter().find_map(|tagged| match &tagged.event {
        TimelineEvent::ShareCreate { share_create } => Some(share_create.clone()),
        _ => None,
    });
    let create = create.expect("shareCreate present");
    assert_eq!(create.mode, ShareGrantMode::View);
    assert_eq!(create.scope, ShareGrantScope::OrgMembers);
    assert!(create.ttl.is_none());
}

#[test]
fn participant_control_defaults_to_remove() {
    let yaml = r#"
name: participant-remove
timeline:
  - participantControl:
      participant: bob
"#;
    let scenario: Scenario = serde_yaml::from_str(yaml).expect("scenario parses");
    let control = scenario.timeline.iter().find_map(|tagged| match &tagged.event {
        TimelineEvent::ParticipantControl {
            participant_control,
        } => Some(participant_control.clone()),
        _ => None,
    });
    let control = control.expect("participantControl present");
    assert_eq!(control.action, ParticipantControlAction::Remove);
    assert_eq!(control.participant, "bob");
}
