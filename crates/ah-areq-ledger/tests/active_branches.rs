// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active branches (`specs/Manager-Agent.md` `FM-AREQ41`, `FM-AREQ43`;
//! `specs/REST-Service/API.md` § Active branches): a milestones file declares
//! its landing target with `:landing_branch:`; the ledger reads the spec and
//! milestones files on those branches as it reads the agentic mainlines, and
//! groups campaigns by branch. Real git repositories, no mocks (see
//! `common/mod.rs`).

mod common;

use ah_areq_ledger::active_branches::{self, BranchStates};
use ah_areq_ledger::{LedgerPolicy, StageClock, compute};
use ah_rest_api_contract::areq_ledger::{AreqListResponse, AreqStage, CampaignState};
use chrono::{DateTime, Utc};
use common::Fixture;

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-24T09:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn plan(landing_branch: Option<&str>, status: &str, cites: &str) -> String {
    let document = landing_branch
        .map(|b| format!("* Document\n  :PROPERTIES:\n  :landing_branch: {b}\n  :END:\n"))
        .unwrap_or_default();
    format!(
        "#+TITLE: Plan Milestones\n{document}{}",
        &Fixture::plan(status, cites)["#+TITLE: Plan\n".len()..]
    )
}

/// `product` and `spec-repo` both plan work landing on `manager-ux`; the
/// branch exists in `product` only, where the plan has moved on.
fn fixture() -> Fixture {
    let fx = Fixture::new();
    fx.commit_file(
        "product",
        "agents",
        "milestones/Ux.milestones.org",
        &plan(Some("manager-ux"), "planned", "=P-AREQ1="),
    );
    fx.commit_file(
        "product",
        "agents",
        "milestones/Other.milestones.org",
        &plan(None, "planned", "nothing"),
    );
    fx.commit_file(
        "spec-repo",
        "latest",
        "milestones/Ux.milestones.org",
        &plan(Some("manager-ux"), "planned", "nothing"),
    );
    fx.git("product", &["branch", "manager-ux", "agents"]);
    fx.commit_file(
        "product",
        "manager-ux",
        "milestones/Ux.milestones.org",
        &plan(Some("manager-ux"), "in_progress", "=P-AREQ1="),
    );
    fx.commit_file(
        "product",
        "manager-ux",
        "specs/Product.md",
        "# Product\n\n### P-AREQ1: Ledger works\n\nThe ledger works.\n\n### P-AREQ2: Maybe later [status:proposed]\n\nA proposal in a file.\n\n### P-AREQ3: Old idea [status:superseded by P-AREQ1]\n\nReplaced.\n\n### P-AREQ4: On the branch [status:proposed]\n\nOrigin: operator, 2026-11-24, conversation conv_9\n\nProposed on the active branch.\n",
    );
    fx
}

fn ledger(fx: &Fixture) -> (ah_areq_ledger::LedgerInput, AreqListResponse) {
    let input = fx.reader().read();
    assert!(input.errors.is_empty(), "{:?}", input.errors);
    let ledger = compute(
        &input,
        &LedgerPolicy::default(),
        &mut StageClock::default(),
        now(),
    );
    (input, ledger)
}

#[test]
fn plans_group_under_their_landing_branch_or_their_agentic_mainline() {
    let fx = fixture();
    let (input, ledger) = ledger(&fx);
    let branches = active_branches::active_branches(&input, &ledger, now(), BranchStates::All);
    let ids: Vec<&str> = branches.items.iter().map(|b| b.id.as_str()).collect();
    // spec-repo plans nothing for its own mainline, so `latest` has no group.
    assert_eq!(ids, vec!["branch:manager-ux", "branch:agents"]);

    let ux = &branches.items[0];
    assert_eq!(ux.title, "manager-ux");
    assert_eq!(ux.state, CampaignState::Running);
    let campaigns: Vec<(&str, &str, CampaignState)> = ux
        .campaigns
        .iter()
        .map(|c| (c.repo.as_str(), c.branch.as_str(), c.state))
        .collect();
    // product's plan is read on the branch, where it has started; spec-repo
    // has no such branch, so its plan is read on its agentic mainline.
    assert_eq!(
        campaigns,
        vec![
            ("product", "manager-ux", CampaignState::Running),
            ("spec-repo", "latest", CampaignState::Planned),
        ]
    );
    assert_eq!(
        branches.items[1].campaigns[0].plan_path,
        "milestones/Other.milestones.org"
    );
}

#[test]
fn cards_on_an_active_branch_are_in_the_ledger_with_the_branch_in_their_key() {
    let fx = fixture();
    let (_, ledger) = ledger(&fx);
    let p4 = ledger
        .items
        .iter()
        .find(|e| e.id.as_deref() == Some("P-AREQ4"))
        .expect("the card proposed on the active branch");
    assert_eq!(p4.key, "product:P-AREQ4@manager-ux");
    assert_eq!(p4.stage, AreqStage::Proposed);
    assert_eq!(p4.branches, vec!["manager-ux"]);
    assert_eq!(p4.active_branch.as_deref(), Some("manager-ux"));
    assert!(
        p4.global,
        "an active branch's proposals are tracked globally"
    );
    assert_eq!(p4.conversation_id.as_deref(), Some("conv_9"));

    // A card on the mainline and the active branch keeps its mainline key;
    // its active branch is the one its citing plan declares.
    let p1 = ledger.items.iter().find(|e| e.key == "product:P-AREQ1").unwrap();
    assert_eq!(p1.branches, vec!["agents", "dev", "manager-ux"]);
    assert_eq!(p1.active_branch.as_deref(), Some("manager-ux"));
    assert_eq!(p1.stage, AreqStage::Planned);
    // A card no plan cites, on the mainline only, has none.
    let p2 = ledger.items.iter().find(|e| e.key == "product:P-AREQ2").unwrap();
    assert_eq!(p2.active_branch, None);
}

#[test]
fn a_branch_nothing_declares_is_not_read() {
    let fx = Fixture::new();
    fx.git("product", &["branch", "scratch", "agents"]);
    fx.commit_file(
        "product",
        "scratch",
        "specs/Product.md",
        "# Product\n\n### P-AREQ1: Ledger works\n\nThe ledger works.\n\n### P-AREQ9: Scratch [status:proposed]\n\nNot tracked.\n",
    );
    let (_, ledger) = ledger(&fx);
    assert!(ledger.items.iter().all(|e| e.id.as_deref() != Some("P-AREQ9")));
}

#[test]
fn a_branch_whose_plans_are_all_completed_is_not_active() {
    let fx = Fixture::new();
    fx.commit_file(
        "product",
        "agents",
        "milestones/Done.milestones.org",
        &plan(Some("finished"), "completed", "nothing"),
    );
    let (input, ledger) = ledger(&fx);
    let active = active_branches::active_branches(&input, &ledger, now(), BranchStates::Active);
    assert!(active.items.iter().all(|b| b.id != "branch:finished"));
    let all = active_branches::active_branches(&input, &ledger, now(), BranchStates::All);
    let finished = all.items.iter().find(|b| b.id == "branch:finished").unwrap();
    assert_eq!(finished.state, CampaignState::Completed);
}

#[test]
fn a_branch_a_live_session_works_on_is_read_without_a_declaring_plan() {
    let fx = Fixture::new();
    fx.git("product", &["branch", "hotfix", "agents"]);
    fx.commit_file(
        "product",
        "hotfix",
        "specs/Product.md",
        "# Product\n\n### P-AREQ1: Ledger works\n\nThe ledger works.\n\n### P-AREQ8: Hot [status:proposed]\n\nFrom a session.\n",
    );
    let mut reader = fx.reader();
    reader.set_session_branches(vec!["hotfix".into()]);
    let input = reader.read();
    let ledger = compute(
        &input,
        &LedgerPolicy::default(),
        &mut StageClock::default(),
        now(),
    );
    let p8 = ledger.items.iter().find(|e| e.id.as_deref() == Some("P-AREQ8")).unwrap();
    assert_eq!(p8.key, "product:P-AREQ8@hotfix");
}

#[test]
fn work_completed_on_an_active_branch_is_implemented_then_reviewed() {
    let fx = fixture();
    let completed = plan(Some("manager-ux"), "completed", "=P-AREQ1=");
    fx.commit_file(
        "product",
        "manager-ux",
        "milestones/Ux.milestones.org",
        &completed,
    );
    let stage = |fx: &Fixture| {
        let (_, ledger) = ledger(fx);
        ledger.items.iter().find(|e| e.key == "product:P-AREQ1").unwrap().stage
    };
    // Completed on the branch, not yet on agents.
    assert_eq!(stage(&fx), AreqStage::Implemented);
    // `ah review milestone` records the passed review.
    let reviewed = completed.replace(
        ":status: completed\n",
        ":status: completed\n   :review: passed 2026-11-24 by zahary\n",
    );
    fx.commit_file(
        "product",
        "manager-ux",
        "milestones/Ux.milestones.org",
        &reviewed,
    );
    assert_eq!(stage(&fx), AreqStage::Reviewed);
    // The branch lands on agents: reachability takes over.
    fx.merge("product", "manager-ux", "agents");
    assert_eq!(stage(&fx), AreqStage::MergedIntoAgents);
}
