// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate-integration coverage for the Manager Decision Framework (M0).
//!
//! These are the higher-layer tests named in
//! `milestones/Manager-Decision-Making.milestones.org` §M0 Verification.
//! They wire the whole decide pipeline together — prompt assembly from the
//! embedded `ah-lib` templates, the scripted-LLM boundary, action parsing, and
//! the consent boundary — and drive it deterministically with **scripted LLM
//! responses** (no live provider), the unit-layer analogue of the LLM API
//! Proxy / mock-agent scenario mechanism.
//!
//! @tag manager
//! @tag manager-decision
//! @spec milestones/Manager-Decision-Making.milestones.org

use ah_lib_loader::AhLib;
use ah_manager_agent::decision::{
    ConsentBoundary, ConsentDecision, DecisionContext, DecisionFramework, DecisionPoint,
    ManagerActionKind, ManagerSituation, OutstandingRequest, PromptAssembler, ScriptedManagerLlm,
};
use ah_rest_api_contract::SessionAwaitingInputEvent;

fn assembler() -> PromptAssembler {
    PromptAssembler::new(AhLib::embedded())
}

fn ctx_with_spec_root() -> DecisionContext {
    let mut ctx = DecisionContext::neutral("/repo/specs/Public");
    ctx.plan = Some("M0: build the decision framework".into());
    ctx.available_cli_tools = vec!["session.deliver".into(), "feedback.open".into()];
    ctx.instructions_inbox = Some("Prefer minimal dependencies.".into());
    ctx
}

/// M0 verification: given an implementer report OR a parked question, the
/// Manager prompt yields a valid action consistent with the supplied context.
///
/// Exercises all four action kinds through the scripted boundary.
#[tokio::test]
async fn test_manager_decision_framework_action_selection() {
    // (1) A turn-end report → the Manager continues the campaign.
    {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::HeartbeatDecision,
            r#"Report looks healthy. {"action":"continue","message":"please continue"}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let dp = DecisionPoint::turn_end(
            "Implemented the parser; all tests pass.",
            vec!["step 1".into()],
        );
        let out = fw
            .decide(&dp, &ctx_with_spec_root(), &ConsentBoundary::conservative())
            .await
            .expect("decide");
        assert_eq!(out.situation, ManagerSituation::HeartbeatDecision);
        assert_eq!(out.chosen.kind(), ManagerActionKind::Continue);
        assert!(out.may_act(), "continue is always within boundary");
        // The injected context reached the model.
        assert!(out.prompt.full.contains("/repo/specs/Public"));
        assert!(out.prompt.full.contains("M0: build the decision framework"));
    }

    // (2) A turn-end report with an open dependent question, high autonomy →
    // continue while asking async.
    {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::HeartbeatDecision,
            r#"{"action":"continue_while_asking_async","message":"work the independent API layer","feedback_question":"Confirm the storage engine?"}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let mut ctx = ctx_with_spec_root();
        ctx.autonomy_bias = 0.4;
        ctx.outstanding_requests.push(OutstandingRequest {
            request_id: "fr-1".into(),
            question: "Confirm the storage engine?".into(),
            created_at_ms: 0,
            elapsed_ms: 60_000,
            bias: 0.4,
            has_recommendation: false,
        });
        let dp = DecisionPoint::turn_end("Blocked-ish on storage.", vec![]);
        let out = fw.decide(&dp, &ctx, &ConsentBoundary::permissive()).await.expect("decide");
        assert_eq!(
            out.chosen.kind(),
            ManagerActionKind::ContinueWhileAskingAsync
        );
        assert!(out.chosen.feedback_question.is_some());
        assert!(out.may_act());
        // The outstanding request + bias were rendered into the prompt.
        assert!(out.prompt.full.contains("fr-1"));
        assert!(out.prompt.full.contains("bias=0.40"));
    }

    // (3) A parked question, permissive boundary → answer the blocking
    // question so the session resumes.
    {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"Use SQLite for simplicity."}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let dp = DecisionPoint::parked("fr-2", "Which database?", vec!["I need a DB".into()]);
        let out = fw
            .decide(&dp, &ctx_with_spec_root(), &ConsentBoundary::permissive())
            .await
            .expect("decide");
        assert_eq!(out.situation, ManagerSituation::AnswerImplementerQuestion);
        assert_eq!(out.chosen.kind(), ManagerActionKind::AnswerBlockingQuestion);
        assert!(out.may_act());
        assert!(out.prompt.full.contains("Which database?"));
    }

    // (4) A parked question, high autonomy + permissive → make a product
    // decision aligned with the goals.
    {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"make_product_decision","decision":"Adopt offline-first sync per authoritative requirements.","rationale":"Matches :origin: developer feature."}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let mut ctx = ctx_with_spec_root();
        ctx.autonomy_bias = 0.9;
        let dp = DecisionPoint::parked("fr-3", "Offline mode?", vec![]);
        let out = fw.decide(&dp, &ctx, &ConsentBoundary::permissive()).await.expect("decide");
        assert_eq!(out.chosen.kind(), ManagerActionKind::MakeProductDecision);
        assert!(out.may_act());
        assert!(out.prompt.full.contains("0.90"));
    }

    // (5) The consent boundary is enforced in code: a chosen product decision
    // is deferred to the human under the conservative boundary.
    {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"make_product_decision","decision":"Adopt X."}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let dp = DecisionPoint::parked("fr-4", "Adopt X?", vec![]);
        let out = fw
            .decide(&dp, &ctx_with_spec_root(), &ConsentBoundary::conservative())
            .await
            .expect("decide");
        assert!(
            !out.may_act(),
            "conservative boundary defers product decisions"
        );
        assert!(matches!(out.consent, ConsentDecision::DeferToHuman(_)));
    }
}

/// M0 verification: BOTH a parked feedback request and a turn-end report are
/// surfaced to the Manager as decision points, each mapping to the correct
/// situation/template and each producing a valid, progress-keeping action.
#[tokio::test]
async fn test_manager_surfaces_awaiting_and_turn_end() {
    let llm = ScriptedManagerLlm::new()
        .with(
            ManagerSituation::HeartbeatDecision,
            r#"{"action":"continue","message":"please continue"}"#,
        )
        .with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"Yes, proceed."}"#,
        );
    let fw = DecisionFramework::new(assembler(), llm);

    // Decision point A: a session parked on a feedback request, surfaced from
    // the SessionAwaitingInput lifecycle event (Session-Lifecycle M3).
    let awaiting = SessionAwaitingInputEvent {
        request: b"fr-100".to_vec(),
        timestamp: 42,
        kind: Default::default(),
    };
    let parked = DecisionPoint::from_awaiting_input(
        &awaiting,
        "Should the export include archived rows?",
        vec!["I opened a question".into()],
    );
    assert_eq!(
        parked.situation(),
        ManagerSituation::AnswerImplementerQuestion,
        "a parked session is surfaced as the answer-question situation"
    );

    // Decision point B: an implementer that ended its turn with a report.
    let turn_end = DecisionPoint::turn_end(
        "Finished the migration script; ready for review.",
        vec!["ran the migration".into()],
    );
    assert_eq!(
        turn_end.situation(),
        ManagerSituation::HeartbeatDecision,
        "a turn-end report is surfaced as the heartbeat-decision situation"
    );

    // Both decision points drive the Manager to a valid, progress-keeping
    // action — i.e. both are treated as decision points that prevent a halt.
    let out_parked = fw
        .decide(
            &parked,
            &ctx_with_spec_root(),
            &ConsentBoundary::permissive(),
        )
        .await
        .expect("decide parked");
    assert_eq!(
        out_parked.chosen.kind(),
        ManagerActionKind::AnswerBlockingQuestion
    );
    assert!(out_parked.chosen.keeps_progress());
    assert!(out_parked.prompt.full.contains("archived rows"));

    let out_turn_end = fw
        .decide(
            &turn_end,
            &ctx_with_spec_root(),
            &ConsentBoundary::conservative(),
        )
        .await
        .expect("decide turn-end");
    assert_eq!(out_turn_end.chosen.kind(), ManagerActionKind::Continue);
    assert!(out_turn_end.chosen.keeps_progress());

    // The two decision points selected two *different* templates — proving both
    // are surfaced distinctly, not collapsed into one.
    assert_ne!(out_parked.situation, out_turn_end.situation);
}
