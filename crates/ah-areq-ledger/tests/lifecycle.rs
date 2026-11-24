// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `areq_ledger_lifecycle_stages` (FM15): an AREQ walks the delivery path as
//! the fixture's files, branches and tags change; rejected, superseded and
//! withdrawn are terminal. Real git repositories, no mocks (see
//! `common/mod.rs`).

mod common;

use ah_areq_ledger::ops::{self, Proposal, record_key};
use ah_areq_ledger::{LedgerPolicy, StageClock, compute};
use ah_rest_api_contract::areq_ledger::{AreqEntry, AreqListResponse, AreqStage};
use chrono::{DateTime, Duration, Utc};
use common::Fixture;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-18T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn ledger(fixture: &Fixture, clock: &mut StageClock, at: DateTime<Utc>) -> AreqListResponse {
    let input = fixture.reader().read();
    assert!(input.errors.is_empty(), "{:?}", input.errors);
    compute(&input, &LedgerPolicy::default(), clock, at)
}

fn entry<'a>(ledger: &'a AreqListResponse, key: &str) -> &'a AreqEntry {
    ledger.items.iter().find(|e| e.key == key).unwrap_or_else(|| {
        panic!(
            "no {key} in {:?}",
            ledger.items.iter().map(|e| &e.key).collect::<Vec<_>>()
        )
    })
}

#[test]
fn areq_ledger_lifecycle_stages() {
    let fx = Fixture::new();
    let mut clock = StageClock::default();
    let stage = |clock: &mut StageClock| entry(&ledger(&fx, clock, now()), "product:P-AREQ1").stage;

    // In a spec file, untagged, cited by no milestone.
    assert_eq!(stage(&mut clock), AreqStage::Approved);

    // A plan on the integration branch cites it.
    fx.commit_file(
        "product",
        "agents",
        "milestones/Plan.milestones.org",
        &Fixture::plan("planned", "=P-AREQ1="),
    );
    assert_eq!(stage(&mut clock), AreqStage::Planned);

    // The milestone completes on agents: the completing work is on the
    // integration branch.
    fx.commit_file(
        "product",
        "agents",
        "milestones/Plan.milestones.org",
        &Fixture::plan("completed", "=P-AREQ1="),
    );
    assert_eq!(stage(&mut clock), AreqStage::MergedIntoAgents);

    // Promoted to the mainline.
    fx.merge("product", "agents", "dev");
    assert_eq!(stage(&mut clock), AreqStage::LandedOnMainline);

    // Released.
    fx.git("product", &["tag", "-a", "v1.0.0", "-m", "release", "dev"]);
    let shipped = ledger(&fx, &mut clock, now());
    let p1 = entry(&shipped, "product:P-AREQ1");
    assert_eq!(p1.stage, AreqStage::Shipped);
    assert_eq!(p1.milestones.len(), 1);
    assert_eq!(p1.milestones[0].id, "M1");
    assert_eq!(p1.branches, vec!["agents", "dev"]);
}

#[test]
fn tagged_headings_are_proposed_or_terminal() {
    let fx = Fixture::new();
    let ledger = ledger(&fx, &mut StageClock::default(), now());
    assert_eq!(entry(&ledger, "product:P-AREQ2").stage, AreqStage::Proposed);
    let p3 = entry(&ledger, "product:P-AREQ3");
    assert_eq!(p3.stage, AreqStage::Superseded);
    assert_eq!(p3.superseded_by.as_deref(), Some("P-AREQ1"));
    // A spec repository's AREQ, on `latest`.
    assert_eq!(
        entry(&ledger, "spec-repo:S-AREQ1").stage,
        AreqStage::Approved
    );
    assert_eq!(ledger.counts["proposed"], 1);
    assert_eq!(ledger.counts["superseded"], 1);
}

#[test]
fn a_proposal_is_proposed_then_approved_then_becomes_its_heading() {
    let fx = Fixture::new();
    let mut clock = StageClock::default();
    let record = ops::propose(
        fx.root(),
        Proposal {
            repo: "product".into(),
            spec: "specs/Product.md".into(),
            title: "Ledger in the TUI".into(),
            text: "The TUI shows the ledger.".into(),
            conversation: Some("conv_1".into()),
            origin: Some("operator: show it in the TUI".into()),
            ..Default::default()
        },
        now(),
    )
    .unwrap();
    let key = record.key.ledger_key();
    assert_eq!(key, "proposal:ledger-in-the-tui");

    let proposed = ledger(&fx, &mut clock, now());
    let entry_now = entry(&proposed, &key);
    assert_eq!(entry_now.stage, AreqStage::Proposed);
    assert!(entry_now.global);
    assert_eq!(entry_now.conversation_id.as_deref(), Some("conv_1"));
    assert_eq!(entry_now.stage_since, Some(now()));

    // Reword, then approve: the next number of the namespace its spec file uses.
    ops::reword(
        fx.root(),
        &record.key,
        None,
        Some("The TUI shows the AREQ ledger."),
    )
    .unwrap();
    let input = fx.reader().read();
    let approved = ops::approve(fx.root(), &input, &record.key, None, None, now()).unwrap();
    assert_eq!(approved.assigned_id.as_deref(), Some("P-AREQ4"));
    let after = ledger(&fx, &mut clock, now());
    let entry_after = entry(&after, &key);
    assert_eq!(entry_after.stage, AreqStage::Approved);
    assert_eq!(entry_after.text, "The TUI shows the AREQ ledger.");
    assert_eq!(
        entry_after.approval.as_ref().unwrap().assigned_id.as_deref(),
        Some("P-AREQ4")
    );
    assert!(entry_after.stage.is_undelivered());

    // A second approval is refused: it is no longer proposed.
    let again = ops::approve(fx.root(), &input, &record.key, None, None, now());
    assert!(matches!(again, Err(ops::OpError::Conflict(_))));

    // The spec edit lands: the proposal becomes the committed heading and
    // keeps its record's metadata.
    let spec = fx.git("product", &["show", "agents:specs/Product.md"]);
    fx.commit_file(
        "product",
        "agents",
        "specs/Product.md",
        &format!("{spec}\n### P-AREQ4: Ledger in the TUI [status:approved]\n\nThe TUI shows the AREQ ledger.\n"),
    );
    let landed = ledger(&fx, &mut clock, now());
    assert!(landed.items.iter().all(|e| e.key != key));
    let committed = entry(&landed, "product:P-AREQ4");
    assert_eq!(committed.stage, AreqStage::Approved);
    assert_eq!(committed.conversation_id.as_deref(), Some("conv_1"));
    assert!(committed.approval.is_some());
}

#[test]
fn rejected_and_withdrawn_proposals_are_terminal() {
    let fx = Fixture::new();
    let propose = |title: &str| {
        ops::propose(
            fx.root(),
            Proposal {
                repo: "spec-repo".into(),
                spec: "specs/S.md".into(),
                title: title.into(),
                text: "t".into(),
                ..Default::default()
            },
            now(),
        )
        .unwrap()
    };
    let a = propose("A");
    let b = propose("B");
    ops::reject(fx.root(), &a.key, Some("not now"), now()).unwrap();
    ops::withdraw(fx.root(), &b.key, None, now()).unwrap();
    let ledger = ledger(&fx, &mut StageClock::default(), now());
    let rejected = entry(&ledger, "proposal:a");
    assert_eq!(rejected.stage, AreqStage::Rejected);
    assert_eq!(
        rejected.rejection.as_ref().unwrap().reason.as_deref(),
        Some("not now")
    );
    assert_eq!(entry(&ledger, "proposal:b").stage, AreqStage::Withdrawn);
    for key in ["proposal:a", "proposal:b"] {
        let record_key = record_key(key).unwrap();
        assert!(
            ops::approve(
                fx.root(),
                &fx.reader().read(),
                &record_key,
                None,
                None,
                now()
            )
            .is_err()
        );
        assert!(ops::reword(fx.root(), &record_key, Some("x"), None).is_err());
    }
}

#[test]
fn an_approved_areq_with_no_stage_change_becomes_stuck() {
    let fx = Fixture::new();
    let mut clock = StageClock::default();
    let first = ledger(&fx, &mut clock, now());
    assert!(!entry(&first, "product:P-AREQ1").stuck);
    let later = ledger(&fx, &mut clock, now() + Duration::days(3));
    assert!(entry(&later, "product:P-AREQ1").stuck);
    assert!(
        !entry(&later, "product:P-AREQ2").stuck,
        "a proposal is never stuck"
    );
    assert_eq!(
        later.counts["stuck"], 2,
        "P-AREQ1 and S-AREQ1; nothing terminal or proposed"
    );
}

#[test]
fn a_cards_provenance_approver_overrides_and_origin_reach_its_entry() {
    use ah_rest_api_contract::areq_ledger::{AreqApprover, AreqPerson, AreqProvenance};
    let fx = Fixture::new();
    fx.commit_file(
        "product",
        "agents",
        "specs/Policy.md",
        "# Policy\n\n### Q-AREQ1: By policy [status:approved by policy:judgement] [origin:agent] [approved-by:policy:judgement]\n\nOrigin: operator, 2026-11-19, conversation conv_7\n\"approve the plain ones\"\n\nPlain ones are approved.\n\n### Q-AREQ2: Overridden [status:approved] [origin:developer] [approved-by:zahary/founder]\n\nNew words.\n\nOverridden: zahary/founder over ivan/developer, 2026-11-20: \"no\"\n",
    );
    let ledger = ledger(&fx, &mut StageClock::default(), now());
    let q1 = entry(&ledger, "product:Q-AREQ1");
    assert_eq!(q1.stage, AreqStage::Approved);
    assert_eq!(q1.provenance, Some(AreqProvenance::Agent));
    assert_eq!(
        q1.approved_by,
        Some(AreqApprover::Policy {
            policy: "judgement".into()
        })
    );
    assert_eq!(q1.conversation_id.as_deref(), Some("conv_7"));
    assert!(q1.origin.as_deref().unwrap().contains("approve the plain ones"));
    assert_eq!(q1.text, "Plain ones are approved.");
    let q2 = entry(&ledger, "product:Q-AREQ2");
    assert_eq!(q2.provenance, Some(AreqProvenance::Developer));
    assert_eq!(
        q2.approved_by,
        Some(AreqApprover::Person(AreqPerson {
            person: "zahary".into(),
            role: Some("founder".into())
        }))
    );
    assert_eq!(q2.overrides.len(), 1);
    assert_eq!(q2.overrides[0].message, "\"no\"");
    // On the wire: the approver is `{ "policy" }` or `{ "person", "role" }`.
    let json = serde_json::to_value(q1).unwrap();
    assert_eq!(
        json["approvedBy"],
        serde_json::json!({ "policy": "judgement" })
    );
    assert_eq!(json["provenance"], "agent");

    // `approvedByPolicy` lists the agent-added one only.
    let filter = ah_areq_ledger::AreqFilter {
        approved_by_policy: true,
        ..Default::default()
    };
    let keys: Vec<_> = filter.apply(&ledger).items.into_iter().map(|e| e.key).collect();
    assert_eq!(keys, vec!["product:Q-AREQ1"]);
}
