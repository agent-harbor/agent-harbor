// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `areq_ledger_lifecycle_stages` (FM15): an AREQ walks the delivery path as
//! the fixture's files, branches and tags change; rejected, superseded and
//! withdrawn are terminal. Real git repositories, no mocks (see
//! `common/mod.rs`).

mod common;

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
