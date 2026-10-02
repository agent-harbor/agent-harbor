// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Capability-Model **CM1** — the mode-aware `(agent, version, mode)`
//! capability model, and the proof that re-expressing the question validity gate
//! against the mode axis preserves its behavior.
//!
//! @tag agent-question
//! @spec specs/Agent-Capability-Model.md

use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::capabilities::{
    AgentMode, QuestionTransport, capability_for, classify_question,
};
use ah_scenario_format::agent_question::modes::{
    DEFAULT_MODE, PLAN_MODE, mode_offers_tool, question_available_in_mode,
};
use ah_scenario_format::{ExpectedAnswer, QuestionKind, QuestionOption, QuestionSpec};

fn q(kind: QuestionKind) -> QuestionSpec {
    let options = if kind.is_choice() {
        Some(vec![
            QuestionOption {
                id: Some("a".into()),
                label: "A".into(),
                description: None,
                preview: None,
                recommended: Some(true),
            },
            QuestionOption {
                id: Some("b".into()),
                label: "B".into(),
                description: None,
                preview: None,
                recommended: None,
            },
        ])
    } else {
        None
    };
    let expected_answer = match kind {
        QuestionKind::FreeForm => ExpectedAnswer {
            text: Some("x".into()),
            ..Default::default()
        },
        QuestionKind::Confirmation => ExpectedAnswer {
            confirm: Some(true),
            ..Default::default()
        },
        _ => ExpectedAnswer {
            option_ids: Some(vec!["a".into()]),
            ..Default::default()
        },
    };
    QuestionSpec {
        id: Some("q".into()),
        prompt: "P?".into(),
        header: None,
        kind,
        placeholder: None,
        options,
        expected_answer,
    }
}

/// CM1 verification: capability lookups resolve per `(agent, version, mode)`; a
/// mode-gated tool (Codex `request_user_input` in plan) is available only in that
/// mode, and mode ids are normalized.
#[test]
fn test_capability_model_keys_on_agent_version_mode() {
    // Codex request_user_input: plan-only.
    assert!(mode_offers_tool(
        QuestionAgent::Codex,
        None,
        PLAN_MODE,
        "request_user_input"
    ));
    assert!(!mode_offers_tool(
        QuestionAgent::Codex,
        None,
        DEFAULT_MODE,
        "request_user_input"
    ));

    // The mode-aware question facet reproduces that gate at every version.
    assert!(question_available_in_mode(
        QuestionAgent::Codex,
        Some("v0.11.1-acp"),
        AgentMode::Plan
    ));
    assert!(!question_available_in_mode(
        QuestionAgent::Codex,
        Some("v0.11.1-acp"),
        AgentMode::Default
    ));

    // A non-plan-gated agent's tool is available in its default mode, in every
    // driven mode.
    assert!(mode_offers_tool(
        QuestionAgent::Gemini,
        None,
        DEFAULT_MODE,
        "ask_user"
    ));
    for mode in [AgentMode::Default, AgentMode::Plan] {
        assert!(question_available_in_mode(
            QuestionAgent::Gemini,
            None,
            mode
        ));
    }
}

/// CM1 verification: re-expressing `classify` against the mode axis yields the
/// SAME Supported/Invalid decision it produced before, for every
/// `(agent, version, kind, mode)`. We compute the pre-CM1 reference decision
/// directly from the flat capability facets and require exact agreement.
#[test]
fn test_question_classify_preserved_over_mode_axis() {
    let versions: &[Option<&str>] = &[
        None,
        // An in-window Claude CLI release with no archive of its own: it only
        // resolves through the change-point rule, so this row would go silently
        // vacuous if that regressed.
        Some("2.1.272"),
        Some("v0.16.1-acp"),
        Some("1.2.27"),
        Some("1.14.35"),
        Some("0.2.73"),
        Some("v0.11.1-acp"),
    ];
    let kinds = [
        QuestionKind::SingleChoice,
        QuestionKind::MultiChoice,
        QuestionKind::FreeForm,
        QuestionKind::Confirmation,
    ];
    let modes = [AgentMode::Default, AgentMode::Plan];

    for &agent in QuestionAgent::ALL {
        for &version in versions {
            for &kind in &kinds {
                for &mode in &modes {
                    let got = classify_question(
                        &q(kind),
                        agent,
                        version,
                        mode,
                        QuestionTransport::Native,
                    )
                    .is_supported();
                    let want = reference_supported(agent, version, kind, mode);
                    assert_eq!(
                        got,
                        want,
                        "classify drift for {} v={version:?} kind={kind:?} mode={mode:?}: \
                         mode-aware={got} reference={want}",
                        agent.label()
                    );
                }
            }
        }
    }
}

/// The pre-CM1 reference decision computed directly from the flat capability
/// facets (mechanism present, tool surfaced over Native, plan-mode gate, kind
/// supported, single-question batch within max). This is the behavior CM1 must
/// preserve.
fn reference_supported(
    agent: QuestionAgent,
    version: Option<&str>,
    kind: QuestionKind,
    mode: AgentMode,
) -> bool {
    let Some(cap) = capability_for(agent, version) else {
        return false;
    };
    if cap.mechanism.is_none() {
        return false;
    }
    if cap.plan_mode_only && mode != AgentMode::Plan {
        return false;
    }
    if !cap.surfaced_over.contains(&QuestionTransport::Native) {
        return false;
    }
    if 1 > cap.max_questions {
        return false;
    }
    cap.supported_kinds.contains(&kind)
}
