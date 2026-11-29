// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `areq_ledger_rebuild_equals_incremental` (FM15, `FM-AREQ40`): the ledger
//! kept current across a series of changes equals a ledger rebuilt from
//! scratch (a new reader with an empty snapshot cache and an empty stage
//! clock), and a reader that skipped every intermediate state (every change
//! "event" dropped) converges to it at its next computation. Real git
//! repositories, no mocks (see `common/mod.rs`).

mod common;

use ah_areq_ledger::card::Person;
use ah_areq_ledger::card_edit::CardStatus;
use ah_areq_ledger::writes::{self, Decision, NewProposal};
use ah_areq_ledger::{LedgerPolicy, StageClock, compute};
use ah_rest_api_contract::areq_ledger::AreqListResponse;
use chrono::{DateTime, Utc};
use common::Fixture;

fn at(hour: u32) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&format!("2026-11-18T{hour:02}:00:00Z"))
        .unwrap()
        .with_timezone(&Utc)
}

/// One change to the fixture workspace.
type Change = Box<dyn Fn(&Fixture)>;

/// The ledger without ages, which only a long-lived clock knows.
fn ageless(mut ledger: AreqListResponse) -> AreqListResponse {
    for item in &mut ledger.items {
        item.stage_since = None;
    }
    ledger.computed_at = at(0);
    ledger
}

#[test]
fn areq_ledger_rebuild_equals_incremental() {
    let fx = Fixture::new();
    let policy = LedgerPolicy::default();

    // The incremental reader computes after every change.
    let mut incremental = fx.reader();
    let mut incremental_clock = StageClock::default();
    // The lagging reader computes once at the start and once at the end:
    // every change in between is an event it never saw.
    let mut lagging = fx.reader();
    let mut lagging_clock = StageClock::default();
    let _ = compute(&lagging.read(), &policy, &mut lagging_clock, at(1));

    let changes: Vec<Change> = vec![
        Box::new(|fx| {
            fx.commit_file(
                "product",
                "agents",
                "milestones/Plan.milestones.org",
                &Fixture::plan("planned", "=P-AREQ1="),
            )
        }),
        Box::new(|fx| {
            let input = fx.reader().read();
            writes::propose(
                &input,
                NewProposal {
                    repo: "spec-repo".into(),
                    spec: "specs/S.md".into(),
                    branch: None,
                    namespace: None,
                    title: "Second spec requirement".into(),
                    text: "More.".into(),
                    words: "\"more, please\"".into(),
                    conversation: Some("conv_1".into()),
                    status: CardStatus::Proposed,
                    by: "manager".into(),
                    policy: Some("judgement".into()),
                },
                at(2),
            )
            .unwrap();
        }),
        Box::new(|fx| {
            fx.commit_file(
                "product",
                "agents",
                "milestones/Plan.milestones.org",
                &Fixture::plan("completed", "=P-AREQ1="),
            )
        }),
        Box::new(|fx| fx.merge("product", "agents", "dev")),
        Box::new(|fx| {
            let input = fx.reader().read();
            let by = Person {
                person: "zahary".into(),
                role: None,
            };
            writes::decide(
                &input,
                "spec-repo:S-AREQ2",
                Decision::Approve {
                    by,
                    title: None,
                    text: None,
                },
                "zahary",
                at(3),
            )
            .unwrap();
        }),
    ];
    let mut last = None;
    for (step, change) in changes.iter().enumerate() {
        change(&fx);
        let ledger = compute(&incremental.read(), &policy, &mut incremental_clock, at(4));
        if let Some(previous) = &last {
            assert_ne!(
                ageless(ledger.clone()).revision,
                *previous,
                "step {step} changed the workspace but not the revision"
            );
        }
        last = Some(ageless(ledger).revision);
    }

    let kept = ageless(compute(
        &incremental.read(),
        &policy,
        &mut incremental_clock,
        at(5),
    ));
    let rebuilt = ageless(compute(
        &fx.reader().read(),
        &policy,
        &mut StageClock::default(),
        at(5),
    ));
    let converged = ageless(compute(&lagging.read(), &policy, &mut lagging_clock, at(5)));

    assert_eq!(
        kept, rebuilt,
        "a rebuild from scratch must equal the kept ledger"
    );
    assert_eq!(
        converged, rebuilt,
        "a reader that missed every change must converge"
    );
    assert_eq!(kept.revision, rebuilt.revision);
    assert!(kept.complete);
}

#[test]
fn an_unreadable_journal_makes_the_ledger_incomplete_not_empty() {
    let fx = Fixture::new();
    // A file where the Manager Journal directory should be.
    std::fs::create_dir_all(fx.root().join(".ah")).unwrap();
    std::fs::write(fx.root().join(".ah/manager-journal"), "not a directory").unwrap();
    let ledger = compute(
        &fx.reader().read(),
        &LedgerPolicy::default(),
        &mut StageClock::default(),
        at(1),
    );
    assert!(!ledger.complete);
    assert_eq!(ledger.errors.len(), 1);
    assert!(ledger.items.iter().any(|e| e.key == "product:P-AREQ1"));
}

#[test]
fn the_fingerprint_changes_exactly_when_a_ref_moves() {
    let fx = Fixture::new();
    let mut reader = fx.reader();
    assert_eq!(reader.fingerprint(), None, "nothing read yet");
    let _ = reader.read();
    let before = reader.fingerprint().expect("after a read");
    assert_eq!(reader.fingerprint().unwrap(), before, "nothing moved");
    // A commit on a branch (what a push or a fetch also does to a ref).
    fx.commit_file(
        "product",
        "agents",
        "milestones/Plan.milestones.org",
        &Fixture::plan("planned", "=P-AREQ1="),
    );
    let moved = reader.fingerprint().unwrap();
    assert_ne!(moved, before);
    // A new tag moves it too.
    fx.git("product", &["tag", "v9.9.9", "agents"]);
    assert_ne!(reader.fingerprint().unwrap(), moved);
}
