// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An AREQ write is one commit editing a card, on a new `areq/<kind>-<id>`
//! branch on top of the branch that holds the card, made without touching a
//! checkout (`crate::spec_edit`, `crate::card_edit`). Real git repositories,
//! no mocks (see `common/mod.rs`).

mod common;

use ah_areq_ledger::card::Person;
use ah_areq_ledger::card_edit::{CardStatus, retag_card};
use ah_areq_ledger::spec_edit::{
    EditKind, branch_commit, branch_name, commit_on_new_branch, file_at,
};
use common::Fixture;

#[test]
fn a_card_edit_is_one_commit_on_a_new_branch_and_the_checkout_is_untouched() {
    let fx = Fixture::new();
    let at = chrono::DateTime::parse_from_rfc3339("2026-11-24T09:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let repo = fx.repo("product");
    let agents = fx.git("product", &["rev-parse", "agents"]).trim().to_string();
    let spec = file_at(&repo, &agents, "specs/Product.md").expect("the spec file");
    let approver = Person {
        person: "zahary".into(),
        role: None,
    };
    let edited = retag_card(&spec, "P-AREQ2", &CardStatus::ApprovedByOperator(approver)).unwrap();
    let branch = branch_name(EditKind::Approve, "P-AREQ2");
    let commit = commit_on_new_branch(
        &repo,
        &agents,
        "specs/Product.md",
        &edited,
        &branch,
        "spec(areq): approve P-AREQ2\n",
        at,
    )
    .unwrap();

    assert_eq!(
        branch_commit(&repo, &branch).as_deref(),
        Some(commit.as_str())
    );
    assert_eq!(
        fx.git("product", &["rev-parse", &format!("{commit}^")]).trim(),
        agents
    );
    let changed = fx.git("product", &["diff", "--name-only", &agents, &commit]);
    assert_eq!(changed.trim(), "specs/Product.md");
    assert!(
        file_at(&repo, &commit, "specs/Product.md").unwrap().contains(
            "### P-AREQ2: Maybe later [status:approved] [origin:developer] [approved-by:zahary]"
        )
    );
    assert_eq!(fx.git("product", &["status", "--porcelain"]).trim(), "");
    // Dated when the write was decided.
    let date = fx.git("product", &["log", "-1", "--format=%cI", &commit]);
    assert_eq!(date.trim(), "2026-11-24T09:00:00Z");

    // A prepared write is never overwritten.
    let again = commit_on_new_branch(
        &repo,
        &agents,
        "specs/Product.md",
        "x\n",
        &branch,
        "m\n",
        at,
    );
    assert!(again.is_err());
    assert_eq!(
        branch_commit(&repo, &branch).as_deref(),
        Some(commit.as_str())
    );
}
