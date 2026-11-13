// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M5** verification: the `--auto-answer` category
//! set compiles to the expected [`ConsentBoundary`] flags, and the compiled
//! boundary is the one fed into [`DecisionFramework::decide`].
//!
//! See `specs/Agent-Question-Automation.md` §"Mapping onto
//! `ConsentBoundary`". `questions`/`permissions` → `allow_answer_blocking`;
//! `feedback` → `allow_async_feedback`; `product-decisions` →
//! `allow_product_decision`; `allow_continue` always true; `all` → every flag;
//! `none` → only `allow_continue`.
//!
//! @tag manager
//! @tag manager-decision
//! @spec milestones/Agent-Question-Automation.milestones.org

use ah_domain_types::AutoAnswerCategory as C;
use ah_lib_loader::AhLib;
use ah_manager_agent::decision::{
    ConsentBoundary, ConsentDecision, DecisionContext, DecisionFramework, DecisionPoint,
    ManagerActionKind, ManagerSituation, PromptAssembler, ScriptedManagerLlm,
    consent_boundary_from_categories,
};

fn assembler() -> PromptAssembler {
    PromptAssembler::new(AhLib::embedded())
}

fn boundary(flags: Flags) -> ConsentBoundary {
    ConsentBoundary {
        allow_continue: flags.0,
        allow_async_feedback: flags.1,
        allow_answer_blocking: flags.2,
        allow_answer_permission: flags.3,
        allow_product_decision: flags.4,
    }
}

/// (continue, async_feedback, answer_blocking, answer_permission,
/// product_decision).
type Flags = (bool, bool, bool, bool, bool);

#[test]
fn test_auto_answer_maps_to_consent_boundary() {
    // Each category set → expected flags. `allow_continue` is always true.
    let cases: &[(&[C], Flags)] = &[
        // none / empty → only continue.
        (&[C::None], (true, false, false, false, false)),
        (&[], (true, false, false, false, false)),
        // questions → allow_answer_blocking; permissions →
        // allow_answer_permission, each only its own (operator decision,
        // 2026-11-11).
        (&[C::Questions], (true, false, true, false, false)),
        (&[C::Permissions], (true, false, false, true, false)),
        (
            &[C::Questions, C::Permissions],
            (true, false, true, true, false),
        ),
        // feedback → allow_async_feedback.
        (&[C::Feedback], (true, true, false, false, false)),
        // product-decisions → allow_product_decision.
        (&[C::ProductDecisions], (true, false, false, false, true)),
        // a mixed explicit set turns on exactly its flags.
        (
            &[C::Questions, C::Feedback, C::ProductDecisions],
            (true, true, true, false, true),
        ),
        // all → every gated flag.
        (&[C::All], (true, true, true, true, true)),
    ];

    for (set, expected) in cases {
        let compiled = consent_boundary_from_categories(set);
        assert_eq!(
            compiled,
            boundary(*expected),
            "category set {set:?} must compile to boundary {expected:?}"
        );
        // `allow_continue` is always true, independent of the set.
        assert!(compiled.allow_continue, "continue is always allowed");
    }

    // `all` compiles to the permissive boundary; `none` to conservative-minus
    // -async (only continue).
    assert_eq!(
        consent_boundary_from_categories(&[C::All]),
        ConsentBoundary::permissive()
    );
    let none = consent_boundary_from_categories(&[C::None]);
    assert!(none.allow_continue);
    assert!(!none.allow_async_feedback);
    assert!(!none.allow_answer_blocking);
    assert!(!none.allow_product_decision);
}

/// The compiled boundary is the one actually enforced by
/// `DecisionFramework::decide`: with `--auto-answer all` a chosen
/// `answer_blocking_question` is acted on; with `--auto-answer none` the same
/// chosen action is clamped to `DeferToHuman` (only `allow_continue` survives).
#[tokio::test]
async fn test_auto_answer_boundary_fed_into_decide() {
    let dp = DecisionPoint::parked("fr-1", "Which database?", vec!["I need a DB".into()]);
    let ctx = DecisionContext::neutral("/repo/specs/Public");

    // (a) auto-answer includes questions → boundary allows answer_blocking →
    // the Manager acts on its chosen answer.
    {
        let consent = consent_boundary_from_categories(&[C::Questions]);
        assert!(consent.allow_answer_blocking);
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"Use SQLite."}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let out = fw.decide(&dp, &ctx, &consent).await.expect("decide");
        assert_eq!(out.chosen.kind(), ManagerActionKind::AnswerBlockingQuestion);
        assert!(out.may_act(), "questions enabled → the answer is acted on");
        assert!(matches!(out.consent, ConsentDecision::Act(_)));
    }

    // (b) auto-answer none → boundary leaves only allow_continue → the same
    // chosen answer is deferred to the human.
    {
        let consent = consent_boundary_from_categories(&[C::None]);
        assert!(consent.allow_continue);
        assert!(!consent.allow_answer_blocking);
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"Use SQLite."}"#,
        );
        let fw = DecisionFramework::new(assembler(), llm);
        let out = fw.decide(&dp, &ctx, &consent).await.expect("decide");
        assert_eq!(out.chosen.kind(), ManagerActionKind::AnswerBlockingQuestion);
        assert!(!out.may_act(), "none → the answer is deferred to the human");
        assert!(matches!(out.consent, ConsentDecision::DeferToHuman(_)));
    }
}

/// Answering a permission gate needs `permissions`, and answering a question
/// needs `questions`: neither category permits the other's answer
/// (`specs/Agent-Question-Automation.md` § "Mapping onto `ConsentBoundary`",
/// operator decision 2026-11-11). The Manager is shown the boundary of the
/// wait it answers.
///
/// @tag inbox-prioritization
/// @spec specs/Agent-Question-Automation.md#answering-a-permission-gate
#[tokio::test]
async fn test_a_permission_gate_needs_the_permissions_category() {
    let ctx = DecisionContext::neutral("/repo/specs/Public");
    let gate = DecisionPoint::parked_on_permission(
        "acp-question-1",
        "Permission requested for tool call rm-1",
        vec![],
    );
    let question = DecisionPoint::parked("fr-1", "Which database?", vec![]);
    let decide = |point: DecisionPoint, set: &'static [C]| {
        let ctx = ctx.clone();
        async move {
            let llm = ScriptedManagerLlm::new().with(
                ManagerSituation::AnswerImplementerQuestion,
                r#"{"action":"answer_blocking_question","answer":"Yes."}"#,
            );
            let framework = DecisionFramework::new(assembler(), llm);
            framework
                .decide(&point, &ctx, &consent_boundary_from_categories(set))
                .await
                .expect("decide")
        }
    };

    let questions_at_gate = decide(gate.clone(), &[C::Questions]).await;
    assert!(
        !questions_at_gate.may_act(),
        "questions alone must not answer a permission gate"
    );
    assert!(
        questions_at_gate.prompt.full.contains("answer_blocking=false"),
        "the Manager is shown that it may not answer the gate"
    );
    assert!(
        decide(gate, &[C::Permissions]).await.may_act(),
        "permissions answers a permission gate"
    );
    assert!(
        !decide(question.clone(), &[C::Permissions]).await.may_act(),
        "permissions alone must not answer a question"
    );
    assert!(decide(question, &[C::Questions]).await.may_act());
}
