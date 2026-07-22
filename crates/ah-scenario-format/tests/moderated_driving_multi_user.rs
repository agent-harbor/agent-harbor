// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Moderated-driving multi-USER scenario-format parsing (Session-Sharing **M9**
//! and Multi-Participant-Sessions). This pins the exact wire surface the S2 E2E
//! harness consumes: a full moderated-driving flow where a `collaborator` holds
//! a `suggest` grant, `suggestPropose`s a message that enters the approval
//! queue, and a `manager` `suggestResolve`s it — with participants carrying
//! `orgRole`, plus `assert.suggestions` / `assert.roster` / `assert.audit` /
//! `assert.delivered`. It is the parse-layer coverage the Designing-Automated-Tests
//! decision tree requires below the E2E.
//!
//! @tag session-sharing
//! @tag scenario-format
//! @spec specs/Public/Scenario-Format.md

use ah_scenario_format::{
    Scenario, ShareGrantMode, ShareGrantScope, SuggestDecisionKind, TimelineEvent,
};

const SCENARIO: &str = r#"
name: moderated-driving-multi-user
participants:
  - id: owner
    kind: owner
    displayName: Owner
    orgRole: founder
  - id: collab
    kind: collaborator
    grant: suggest
    displayName: Collaborator
    orgRole: contributor
    ahUserId: ah_user_collab
  - id: manager
    kind: manager
    displayName: Manager
    orgRole: founder
timeline:
  - userInputs:
      - relativeTime: 0
        input: "kick off the task"
        as: owner
  - shareCreate:
      as: owner
      mode: suggest
      scope: org_members
      id: s1
  - participantJoin:
      as: collab
      via: s1
  - suggestPropose:
      as: collab
      input: "please also update the changelog"
      id: p1
      expectAutoApprove: false
  - assert:
      suggestions:
        - from: collab
          proposal: p1
          status: pending
          contains: changelog
  - suggestResolve:
      as: manager
      proposal: p1
      decision: approve
  - assert:
      suggestions:
        - proposal: p1
          status: approved
      roster:
        - id: collab
          kind: collaborator
          state: active
          grant: suggest
      audit:
        - action: mint
          actor: owner
          grant: s1
        - action: approve
          actor: manager
      delivered:
        from: collab
        contains: changelog
"#;

/// A full moderated-driving multi-user scenario deserializes with every field
/// the S2 harness will read: participant `orgRole`s, the collaborator's
/// `suggest` grant, the `suggestPropose` / `suggestResolve` events, and the
/// four assertion vectors.
#[test]
fn parses_moderated_driving_multi_user_scenario() {
    let scenario: Scenario = serde_yaml::from_str(SCENARIO).expect("scenario parses");

    // --- participants (3), carrying orgRole / grant / ahUserId ---
    assert_eq!(scenario.participants.len(), 3);

    let owner = &scenario.participants[0];
    assert_eq!(owner.id, "owner");
    assert_eq!(owner.kind.as_deref(), Some("owner"));
    assert_eq!(owner.org_role.as_deref(), Some("founder"));

    let collab = &scenario.participants[1];
    assert_eq!(collab.id, "collab");
    assert_eq!(collab.kind.as_deref(), Some("collaborator"));
    assert_eq!(collab.org_role.as_deref(), Some("contributor"));
    assert_eq!(collab.ah_user_id.as_deref(), Some("ah_user_collab"));
    assert_eq!(collab.grant, Some(ShareGrantMode::Suggest));

    let manager = &scenario.participants[2];
    assert_eq!(manager.id, "manager");
    assert_eq!(manager.kind.as_deref(), Some("manager"));
    assert_eq!(manager.org_role.as_deref(), Some("founder"));

    // --- collect the timeline events we care about ---
    let mut share_create = None;
    let mut join = None;
    let mut propose = None;
    let mut resolve = None;
    let mut asserts = Vec::new();
    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::ShareCreate { share_create: sc } => share_create = Some(sc.clone()),
            TimelineEvent::ParticipantJoin { participant_join } => {
                join = Some(participant_join.clone())
            }
            TimelineEvent::SuggestPropose { suggest_propose } => {
                propose = Some(suggest_propose.clone())
            }
            TimelineEvent::SuggestResolve { suggest_resolve } => {
                resolve = Some(suggest_resolve.clone())
            }
            TimelineEvent::Assert { assert } => asserts.push(assert.clone()),
            _ => {}
        }
    }

    // --- shareCreate (suggest / org_members) ---
    let share_create = share_create.expect("shareCreate present");
    assert_eq!(share_create.as_actor.as_deref(), Some("owner"));
    assert_eq!(share_create.mode, ShareGrantMode::Suggest);
    assert_eq!(share_create.scope, ShareGrantScope::OrgMembers);
    assert_eq!(share_create.id.as_deref(), Some("s1"));

    // --- participantJoin (collab via s1) ---
    let join = join.expect("participantJoin present");
    assert_eq!(join.as_actor.as_deref(), Some("collab"));
    assert_eq!(join.via.as_deref(), Some("s1"));

    // --- suggestPropose (collab, p1, not auto-approved) ---
    let propose = propose.expect("suggestPropose present");
    assert_eq!(propose.as_actor.as_deref(), Some("collab"));
    assert_eq!(propose.input, "please also update the changelog");
    assert_eq!(propose.id.as_deref(), Some("p1"));
    assert!(!propose.expect_auto_approve);

    // --- suggestResolve (manager approves p1) ---
    let resolve = resolve.expect("suggestResolve present");
    assert_eq!(resolve.as_actor.as_deref(), Some("manager"));
    assert_eq!(resolve.proposal, "p1");
    assert_eq!(resolve.decision, SuggestDecisionKind::Approve);

    // --- assert blocks: first carries a pending suggestion; the second carries
    //     the approved suggestion + roster + audit + delivered ---
    assert_eq!(asserts.len(), 2, "two assert blocks");

    let pending = asserts[0].suggestions.as_ref().expect("first assert.suggestions");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].from.as_deref(), Some("collab"));
    assert_eq!(pending[0].proposal.as_deref(), Some("p1"));
    assert_eq!(pending[0].status.as_deref(), Some("pending"));
    assert_eq!(pending[0].contains.as_deref(), Some("changelog"));

    let approved = asserts[1].suggestions.as_ref().expect("second assert.suggestions");
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].proposal.as_deref(), Some("p1"));
    assert_eq!(approved[0].status.as_deref(), Some("approved"));

    let roster = asserts[1].roster.as_ref().expect("assert.roster");
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].id, "collab");
    assert_eq!(roster[0].kind.as_deref(), Some("collaborator"));
    assert_eq!(roster[0].state.as_deref(), Some("active"));
    assert_eq!(roster[0].grant, Some(ShareGrantMode::Suggest));

    let audit = asserts[1].audit.as_ref().expect("assert.audit");
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0].action, "mint");
    assert_eq!(audit[0].actor.as_deref(), Some("owner"));
    assert_eq!(audit[0].grant.as_deref(), Some("s1"));
    assert_eq!(audit[1].action, "approve");
    assert_eq!(audit[1].actor.as_deref(), Some("manager"));

    let delivered = asserts[1].delivered.as_ref().expect("assert.delivered");
    assert_eq!(delivered.from, "collab");
    assert_eq!(delivered.contains.as_deref(), Some("changelog"));
}
