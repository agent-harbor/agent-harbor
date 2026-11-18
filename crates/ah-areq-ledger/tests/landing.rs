// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Landing an approved AREQ's spec edit (`specs/Manager-Agent.md` § Approving,
//! rewording and rejecting): approval prepares a branch whose one commit adds
//! the card to its governing spec file, on top of the repository's integration
//! branch; once the card is on that branch the ledger shows the landing as
//! landed. Real git repositories, no mocks (see `common/mod.rs`).

mod common;

use ah_areq_ledger::landing::{self, LandingRoute};
use ah_areq_ledger::ops::{self, Proposal};
use ah_areq_ledger::{LedgerPolicy, StageClock, compute};
use ah_rest_api_contract::areq_ledger::{AreqLandingState, AreqStage};
use chrono::{DateTime, Utc};
use common::Fixture;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-18T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn propose_and_approve(fx: &Fixture, repo: &str, spec: &str) -> ah_areq_ledger::record::AreqRecord {
    let record = ops::propose(
        fx.root(),
        Proposal {
            repo: repo.into(),
            spec: spec.into(),
            title: "Ledger in the TUI".into(),
            text: "The TUI shows the AREQ ledger.".into(),
            ..Default::default()
        },
        now(),
    )
    .unwrap();
    let input = fx.reader().read();
    ops::approve(fx.root(), &input, &record.key, None, None, now()).unwrap()
}

#[test]
fn approval_prepares_a_branch_that_adds_the_card_on_top_of_agents() {
    let fx = Fixture::new();
    let approved = propose_and_approve(&fx, "product", "specs/Product.md");
    let input = fx.reader().read();
    let prepared = landing::prepare(fx.root(), &input, &approved.key).expect("prepared");

    assert_eq!(prepared.branch, "areq/approve-p-areq4");
    assert_eq!(
        prepared.route,
        LandingRoute::LandQueue {
            base: "agents".into()
        }
    );
    let agents = fx.git("product", &["rev-parse", "agents"]).trim().to_string();
    let parent = fx.git("product", &["rev-parse", "areq/approve-p-areq4^"]).trim().to_string();
    assert_eq!(
        parent, agents,
        "one commit on top of the integration branch"
    );
    let changed = fx.git(
        "product",
        &["diff", "--name-only", "agents", "areq/approve-p-areq4"],
    );
    assert_eq!(changed.trim(), "specs/Product.md");
    let spec = fx.git(
        "product",
        &["show", "areq/approve-p-areq4:specs/Product.md"],
    );
    let card =
        "### P-AREQ4: Ledger in the TUI [status:approved]\n\nThe TUI shows the AREQ ledger.\n";
    assert!(spec.contains(card), "{spec}");
    // After the last card of its namespace, before what follows it.
    assert!(spec.find("P-AREQ3").unwrap() < spec.find("P-AREQ4").unwrap());
    // The working tree and the checked-out branch are untouched.
    assert_eq!(fx.git("product", &["status", "--porcelain"]).trim(), "");

    // The record names the prepared branch, still pending a push.
    let record = ah_areq_ledger::record::read_record(fx.root(), &approved.key).unwrap().unwrap();
    let landing = record.landing.unwrap();
    assert_eq!(landing.state, "pending");
    assert_eq!(landing.branch.as_deref(), Some("areq/approve-p-areq4"));
    assert_eq!(landing.via.as_deref(), Some("land_queue"));
}

#[test]
fn preparing_again_reuses_the_branch() {
    let fx = Fixture::new();
    let approved = propose_and_approve(&fx, "product", "specs/Product.md");
    let input = fx.reader().read();
    let first = landing::prepare(fx.root(), &input, &approved.key).unwrap();
    let second = landing::prepare(fx.root(), &fx.reader().read(), &approved.key).unwrap();
    assert_eq!(first.commit, second.commit);
}

#[test]
fn a_spec_repository_lands_through_a_pull_request_to_latest() {
    let fx = Fixture::new();
    let approved = propose_and_approve(&fx, "spec-repo", "specs/S.md");
    let prepared = landing::prepare(fx.root(), &fx.reader().read(), &approved.key).unwrap();
    assert_eq!(
        prepared.route,
        LandingRoute::PullRequest {
            base: "latest".into()
        }
    );
    assert_eq!(prepared.branch, "areq/approve-s-areq2");
}

#[test]
fn only_an_approved_proposal_is_prepared() {
    let fx = Fixture::new();
    let record = ops::propose(
        fx.root(),
        Proposal {
            repo: "product".into(),
            spec: "specs/Product.md".into(),
            title: "Not yet".into(),
            text: "t".into(),
            ..Default::default()
        },
        now(),
    )
    .unwrap();
    assert!(landing::prepare(fx.root(), &fx.reader().read(), &record.key).is_err());
}

#[test]
fn the_ledger_shows_the_landing_landed_once_the_card_is_on_the_branch() {
    let fx = Fixture::new();
    let approved = propose_and_approve(&fx, "product", "specs/Product.md");
    landing::prepare(fx.root(), &fx.reader().read(), &approved.key).unwrap();
    // The landing queue merges the branch into agents.
    fx.merge("product", "areq/approve-p-areq4", "agents");
    let ledger = compute(
        &fx.reader().read(),
        &LedgerPolicy::default(),
        &mut StageClock::default(),
        now(),
    );
    let entry = ledger.items.iter().find(|e| e.key == "product:P-AREQ4").expect("committed");
    assert_eq!(entry.stage, AreqStage::Approved);
    let landing = entry.approval.as_ref().unwrap().landing.as_ref().unwrap();
    assert_eq!(landing.state, AreqLandingState::Landed);
}

#[test]
fn cards_are_inserted_after_the_last_card_of_their_namespace() {
    let spec = "# S\n\n### A-AREQ1: one\n\nx\n\n### B-AREQ1: other\n\ny\n\n## Section\n\nprose\n";
    let out = landing::insert_card(spec, "A", "A-AREQ2", "two", "z");
    assert_eq!(
        out,
        "# S\n\n### A-AREQ1: one\n\nx\n\n### A-AREQ2: two [status:approved]\n\nz\n\n### B-AREQ1: other\n\ny\n\n## Section\n\nprose\n"
    );
    // No card of the namespace: appended at the end.
    let out = landing::insert_card("# S\n\nprose\n", "C", "C-AREQ1", "c", "w");
    assert_eq!(
        out,
        "# S\n\nprose\n\n### C-AREQ1: c [status:approved]\n\nw\n"
    );
}
