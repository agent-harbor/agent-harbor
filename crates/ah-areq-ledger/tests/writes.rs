// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AREQ writes without a record store (`specs/Manager-Agent.md`
//! `FM-AREQ41`, `FM-AREQ50`, § Approving, rewording and rejecting): each is
//! one commit editing the card, on an `areq/<kind>-<id>` branch the ledger
//! reads at once, and lands when the card reaches its target.
//!
//! Real git repositories (see `common/mod.rs`). One stand-in, in
//! `land_registers_with_the_queue_and_pushes`: the fixture repository's
//! `scripts/land_queue.py` only records its arguments, because the real
//! script needs the workspace's record store and the queue's runner; what
//! is under test is that `land` calls it and then pushes, and the push goes
//! to a real bare remote.

mod common;

use ah_areq_ledger::card::Person;
use ah_areq_ledger::card_edit::CardStatus;
use ah_areq_ledger::landing;
use ah_areq_ledger::ops::OpError;
use ah_areq_ledger::writes::{self, Decision, NewProposal};
use ah_areq_ledger::{AreqFilter, LedgerPolicy, StageClock, compute};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::areq_ledger::{
    AreqApprover, AreqEntry, AreqLandingState, AreqLandingVia, AreqListResponse, AreqPerson,
    AreqProvenance, AreqStage,
};
use chrono::{DateTime, Utc};
use common::Fixture;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-24T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn ledger(fx: &Fixture) -> AreqListResponse {
    let input = fx.reader().read();
    assert!(input.errors.is_empty(), "{:?}", input.errors);
    compute(
        &input,
        &LedgerPolicy::default(),
        &mut StageClock::default(),
        now(),
    )
}

fn entry(ledger: &AreqListResponse, key: &str) -> AreqEntry {
    ledger.items.iter().find(|e| e.key == key).cloned().unwrap_or_else(|| {
        panic!(
            "no {key} in {:?}",
            ledger.items.iter().map(|e| &e.key).collect::<Vec<_>>()
        )
    })
}

fn operator() -> Person {
    Person {
        person: "zahary".into(),
        role: Some("founder".into()),
    }
}

fn approve(fx: &Fixture, key: &str) -> Result<writes::Prepared, OpError> {
    writes::decide(
        &fx.reader().read(),
        key,
        Decision::Approve {
            by: operator(),
            title: None,
            text: None,
        },
        "zahary",
        now(),
    )
}

fn proposal(title: &str) -> NewProposal {
    NewProposal {
        repo: "product".into(),
        spec: "specs/Product.md".into(),
        branch: None,
        namespace: None,
        title: title.into(),
        text: format!("{title}, as a requirement."),
        words: format!("\"{title}\""),
        conversation: Some("conv_7".into()),
        status: CardStatus::Proposed,
        by: "manager".into(),
        policy: Some("judgement".into()),
    }
}

#[test]
fn an_approval_shows_at_once_then_queued_then_landed() {
    let fx = Fixture::new();
    let prepared = approve(&fx, "product:P-AREQ2").unwrap();
    assert_eq!(prepared.branch, "areq/approve-p-areq2");
    assert_eq!(prepared.target, "agents");
    // The checkout is untouched.
    assert_eq!(fx.git("product", &["status", "--porcelain"]).trim(), "");

    let p2 = entry(&ledger(&fx), "product:P-AREQ2");
    assert_eq!(p2.stage, AreqStage::Approved);
    assert_eq!(p2.provenance, Some(AreqProvenance::Developer));
    assert_eq!(
        p2.approved_by,
        Some(AreqApprover::Person(AreqPerson {
            person: "zahary".into(),
            role: Some("founder".into())
        }))
    );
    let landing = p2.approval.unwrap().landing.unwrap();
    assert_eq!(landing.state, AreqLandingState::Pending);
    assert_eq!(landing.via, AreqLandingVia::LandQueue);
    assert_eq!(landing.branch.as_deref(), Some("areq/approve-p-areq2"));

    // Pushed: the remote has the branch at the same commit.
    fx.git(
        "product",
        &[
            "update-ref",
            "refs/remotes/origin/areq/approve-p-areq2",
            &prepared.commit,
        ],
    );
    let queued = entry(&ledger(&fx), "product:P-AREQ2").approval.unwrap().landing.unwrap();
    assert_eq!(queued.state, AreqLandingState::Queued);

    // The queue merges it into agents: the card on agents is the approved one.
    fx.merge("product", "areq/approve-p-areq2", "agents");
    let landed = entry(&ledger(&fx), "product:P-AREQ2");
    assert_eq!(landed.stage, AreqStage::Approved);
    assert_eq!(
        landed.approval.unwrap().landing.unwrap().state,
        AreqLandingState::Landed
    );

    // Approved now: a second approval is refused.
    assert!(matches!(
        approve(&fx, "product:P-AREQ2"),
        Err(OpError::Conflict(_))
    ));
}

#[test]
fn an_edit_then_an_approval_stack_and_land_together() {
    let fx = Fixture::new();
    let edit = writes::decide(
        &fx.reader().read(),
        "product:P-AREQ2",
        Decision::Edit {
            title: None,
            text: Some("A proposal, better worded.".into()),
        },
        "zahary",
        now(),
    )
    .unwrap();
    assert_eq!(edit.branch, "areq/edit-p-areq2");
    let edited = entry(&ledger(&fx), "product:P-AREQ2");
    assert_eq!(edited.stage, AreqStage::Proposed);
    assert_eq!(edited.text, "A proposal, better worded.");

    let approval = approve(&fx, "product:P-AREQ2").unwrap();
    let parent = fx.git("product", &["rev-parse", &format!("{}^", approval.commit)]);
    assert_eq!(
        parent.trim(),
        edit.commit,
        "the approval builds on the edit"
    );
    let approved = entry(&ledger(&fx), "product:P-AREQ2");
    assert_eq!(approved.stage, AreqStage::Approved);
    assert_eq!(approved.text, "A proposal, better worded.");
}

#[test]
fn a_rejection_carries_its_reason_and_only_proposals_are_decided() {
    let fx = Fixture::new();
    writes::decide(
        &fx.reader().read(),
        "product:P-AREQ2",
        Decision::Reject {
            reason: Some("not now".into()),
        },
        "zahary",
        now(),
    )
    .unwrap();
    let p2 = entry(&ledger(&fx), "product:P-AREQ2");
    assert_eq!(p2.stage, AreqStage::Rejected);
    let rejection = p2.rejection.unwrap();
    assert_eq!(rejection.reason.as_deref(), Some("not now"));
    assert_eq!(rejection.at, Some(now()));

    // P-AREQ1 is approved (untagged): neither withdrawn nor rejected.
    for decision in [
        Decision::Withdraw { reason: None },
        Decision::Reject { reason: None },
    ] {
        let refused = writes::decide(
            &fx.reader().read(),
            "product:P-AREQ1",
            decision,
            "zahary",
            now(),
        );
        assert!(matches!(refused, Err(OpError::Conflict(_))), "{refused:?}");
    }
    assert!(matches!(
        approve(&fx, "product:P-AREQ9"),
        Err(OpError::NotFound(_))
    ));
}

#[test]
fn a_proposal_is_in_the_ledger_before_it_lands_and_numbers_never_collide() {
    let fx = Fixture::new();
    let first = writes::propose(&fx.reader().read(), proposal("Ledger in the TUI"), now()).unwrap();
    // P-AREQ1..3 are on agents.
    assert_eq!(first.id, "P-REQ4");
    assert_eq!(first.branch, "areq/propose-p-req4");
    let second =
        writes::propose(&fx.reader().read(), proposal("Ledger in the CLI"), now()).unwrap();
    assert_eq!(
        second.id, "P-REQ5",
        "the pending proposal's number is taken"
    );

    let ledger = ledger(&fx);
    let p4 = entry(&ledger, "product:P-REQ4");
    assert_eq!(p4.stage, AreqStage::Proposed);
    assert!(p4.branches.is_empty(), "not on any branch read yet");
    assert_eq!(p4.conversation_id.as_deref(), Some("conv_7"));
    assert_eq!(p4.proposed_by.as_deref(), Some("manager"));
    assert_eq!(p4.proposed_at, Some(now()));
    assert!(p4.origin.as_deref().unwrap().contains("\"Ledger in the TUI\""));
    assert_eq!(p4.text, "Ledger in the TUI, as a requirement.");

    // Its proposer can withdraw it before it lands.
    writes::decide(
        &fx.reader().read(),
        "product:P-REQ4",
        Decision::Withdraw {
            reason: Some("duplicate".into()),
        },
        "manager",
        now(),
    )
    .unwrap();
    assert_eq!(
        entry(&self::ledger(&fx), "product:P-REQ4").stage,
        AreqStage::Withdrawn
    );
}

#[test]
fn a_policy_approved_proposal_is_agent_added_and_awaits_post_hoc_review() {
    let fx = Fixture::new();
    let mut p = proposal("Plain restatement");
    p.status = CardStatus::ApprovedByPolicy("judgement".into());
    writes::propose(&fx.reader().read(), p, now()).unwrap();
    let ledger = ledger(&fx);
    let p4 = entry(&ledger, "product:P-REQ4");
    assert_eq!(p4.stage, AreqStage::Approved);
    assert_eq!(p4.provenance, Some(AreqProvenance::Agent));
    let review = AreqFilter {
        approved_by_policy: true,
        ..Default::default()
    };
    let keys: Vec<String> = review.apply(&ledger).items.into_iter().map(|e| e.key).collect();
    assert_eq!(keys, vec!["product:P-REQ4"]);

    // The operator confirms it: operator-stated from then on.
    approve(&fx, "product:P-REQ4").unwrap();
    let confirmed = entry(&self::ledger(&fx), "product:P-REQ4");
    assert_eq!(confirmed.provenance, Some(AreqProvenance::Developer));
}

#[test]
fn a_proposal_goes_only_to_the_agentic_mainline_or_an_active_branch() {
    let fx = Fixture::new();
    fx.git("product", &["branch", "scratch", "agents"]);
    let mut p = proposal("Elsewhere");
    p.branch = Some("scratch".into());
    let refused = writes::propose(&fx.reader().read(), p, now());
    assert!(matches!(refused, Err(OpError::Invalid(_))), "{refused:?}");
    // A spec repository's proposal targets latest and lands by pull request.
    let mut s = proposal("Spec repo requirement");
    s.repo = "spec-repo".into();
    s.spec = "specs/S.md".into();
    let prepared = writes::propose(&fx.reader().read(), s, now()).unwrap();
    assert_eq!(
        (prepared.id.as_str(), prepared.target.as_str()),
        ("S-REQ2", "latest")
    );
}

#[test]
fn land_registers_with_the_queue_and_pushes() {
    let fx = Fixture::new();
    // A real bare remote for the product repository.
    let remote = fx.root().join("product-remote.git");
    let out = std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&remote)
        .reliable_output()
        .unwrap();
    assert!(out.status.success());
    fx.git(
        "product",
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    // The stand-in landing-queue script (see the header): records its args.
    let script = fx.repo("product").join("scripts/land_queue.py");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    let log = fx.root().join("land-queue.args");
    std::fs::write(
        &script,
        format!(
            "import sys\nopen({:?}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n",
            log.to_str().unwrap()
        ),
    )
    .unwrap();

    approve(&fx, "product:P-AREQ2").unwrap();
    let landed = landing::land(
        &fx.reader().read(),
        "product:P-AREQ2",
        "host:ux-ledger@agent-upgrades",
    )
    .unwrap();
    assert_eq!(landed.state, AreqLandingState::Queued);
    assert_eq!(landed.target, "agents");
    let args = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        args.trim(),
        "register --branch areq/approve-p-areq2 --session host:ux-ledger@agent-upgrades"
    );
    let pushed = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&remote)
        .args(["rev-parse", "refs/heads/areq/approve-p-areq2"])
        .reliable_output()
        .unwrap();
    assert!(pushed.status.success(), "the branch is on the remote");

    // Nothing prepared on P-AREQ1: nothing to land.
    assert!(matches!(
        landing::land(&fx.reader().read(), "product:P-AREQ1", "s"),
        Err(OpError::NotFound(_))
    ));
}

#[test]
fn cross_form_req_and_legacy_areq_reconcile_across_branches_and_writes_without_collision() {
    let fx = Fixture::new();

    // 1. Cross-form write lookup: addressing legacy `### P-AREQ2:` via `product:P-REQ2` locates and approves it,
    // while non-existent `product:P-REQ99` and wrong-namespace `product:Q-REQ2` fail with NotFound.
    assert!(matches!(
        approve(&fx, "product:P-REQ99"),
        Err(OpError::NotFound(_))
    ));
    assert!(matches!(
        approve(&fx, "product:Q-REQ2"),
        Err(OpError::NotFound(_))
    ));
    let prep = approve(&fx, "product:P-REQ2").unwrap();
    assert_eq!(prep.repo, "product");

    // 2. Cross-branch ledger merge + legacy milestone citation:
    // Migrate `P-AREQ1` -> `P-REQ1` on `agents` while `dev` still holds `P-AREQ1` and a milestone cites `P-AREQ1`.
    let spec_file = fx.repo("product").join("specs/Product.md");
    let migrated = std::fs::read_to_string(&spec_file)
        .unwrap()
        .replace("### P-AREQ1:", "### P-REQ1:");
    fx.commit_file("product", "agents", "specs/Product.md", &migrated);
    fx.commit_file(
        "product",
        "agents",
        "milestones/p.milestones.org",
        &Fixture::plan("in_progress", "P-AREQ1"),
    );

    let l = ledger(&fx);
    // `P-REQ1` on `agents` and `P-AREQ1` on `dev` merge into a single `product:P-REQ1` entry,
    // without colliding with `P-AREQ2` or `P-AREQ3`.
    let p1 = entry(&l, "product:P-REQ1");
    assert!(
        p1.branches.contains(&"agents".to_string()) && p1.branches.contains(&"dev".to_string())
    );
    assert_eq!(
        p1.milestones.len(),
        1,
        "legacy P-AREQ1 milestone citation attaches to P-REQ1"
    );
    assert!(
        !l.items.iter().any(|e| e.key == "product:P-AREQ1"),
        "legacy P-AREQ1 on dev must merge into P-REQ1, not duplicate"
    );
    assert!(
        l.items.iter().any(|e| matches!(e.id.as_deref(), Some("P-AREQ2" | "P-REQ2"))),
        "sibling P-AREQ2 must not collide with P-REQ1"
    );
}
