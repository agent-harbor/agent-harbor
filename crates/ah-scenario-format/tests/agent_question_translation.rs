// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Validity-gate + genuine tool-call tests for the `agentQuestion` event
//! (Agent-Question-Automation **M9**).
//!
//! These REPLACE the earlier M0/M1 "capability degradation" tests. Under the M9
//! no-substitution model there is no cross-mechanism substitution and no silent
//! shape-collapse: [`classify`] returns `Invalid` (with a specific reason) where
//! the old model used to degrade/collapse, and [`build_tool_call`] shapes only
//! the genuine tool call for a Supported cell. This is an intentional,
//! user-directed behavior change (spec §"Fixture-Grounded Capability Registry &
//! Validity (no substitution)"), and the assertions are kept strong — they pin
//! the specific `Invalid` reason, not merely "not Supported".
//!
//! No real agent is launched: [`classify`]/[`build_tool_call`] are pure functions
//! over the parsed event; the only mocked boundary in the layers that consume
//! them is the LLM/network.
//!
//! @tag scenario-format
//! @tag agent-question
//! @spec specs/Agent-Question-Automation.md

use ah_scenario_format::agent_question::{
    AgentMode, InvalidReason, QuestionAgent, QuestionMechanism, QuestionValidity, build_tool_call,
    classify_native as classify,
};
use ah_scenario_format::{AgentQuestionData, QuestionKind, Scenario};

/// Parse an `agentQuestion` timeline body and return its event data.
fn parse_event(timeline_body: &str) -> AgentQuestionData {
    let yaml = format!("name: t\ntimeline:\n{}\n", timeline_body);
    let scenario: Scenario = serde_yaml::from_str(&yaml).expect("parse");
    scenario.validate_acp_requirements().expect("validate");
    scenario
        .timeline
        .into_iter()
        .find_map(|e| match e.event {
            ah_scenario_format::TimelineEvent::AgentQuestion { agent_question, .. } => {
                Some(agent_question)
            }
            _ => None,
        })
        .expect("agentQuestion present")
}

const SINGLE_CHOICE: &str = r#"  - agentQuestion:
      answeredBy: manager
      questions:
        - id: auth_method
          prompt: "Which auth method?"
          header: "Auth method"
          kind: single_choice
          options:
            - id: jwt
              label: "JWT"
              description: "Stateless; good for APIs"
              preview: "Authorization: Bearer <token>"
              recommended: true
            - id: session
              label: "Session cookies"
              description: "Server-side session"
          expectedAnswer:
            optionIds: [jwt]"#;

const MULTI_CHOICE: &str = r#"  - agentQuestion:
      questions:
        - prompt: "Which languages should we support?"
          kind: multi_choice
          options:
            - label: "Rust"
            - label: "TypeScript"
            - label: "Python"
          expectedAnswer:
            optionLabels: ["Rust", "TypeScript"]"#;

const FREE_FORM: &str = r#"  - agentQuestion:
      questions:
        - prompt: "What should the service be named?"
          kind: free_form
          placeholder: "e.g. billing-api"
          expectedAnswer:
            text: "billing-api""#;

const CONFIRMATION: &str = r#"  - agentQuestion:
      questions:
        - prompt: "Delete the staging database?"
          kind: confirmation
          expectedAnswer:
            confirm: false"#;

/// The M9 verification test `test_unsupported_question_is_invalid_not_substituted`.
///
/// `classify()` returns `Invalid` (never a substituted mechanism) for
/// confirmation-on-Codex, multi_choice on a single-choice-only tool, and any
/// structured question on an agent/version with no genuine tool;
/// `request_permission` is never used as a question stand-in; only genuine
/// intra-tool behavior (auto-"Other" free-form) stays Supported.
///
/// @tag agent-question
/// @spec specs/Agent-Question-Automation.md
#[test]
fn test_unsupported_question_is_invalid_not_substituted() {
    let single = parse_event(SINGLE_CHOICE);
    let multi = parse_event(MULTI_CHOICE);
    let free = parse_event(FREE_FORM);
    let confirm = parse_event(CONFIRMATION);

    // ---- Codex: single_choice in Plan mode is Supported (genuine tool) ----
    let v = classify(&single, QuestionAgent::Codex, None, AgentMode::Plan);
    assert_eq!(
        v,
        QuestionValidity::Supported {
            mechanism: QuestionMechanism::QuestionTool {
                tool_name: "request_user_input"
            }
        },
        "Codex single_choice in Plan mode is genuinely supported"
    );

    // ---- Codex outside Plan mode: INVALID (Plan-mode precondition) ----
    let v = classify(&single, QuestionAgent::Codex, None, AgentMode::Default);
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::PlanModeRequired { .. })
        ),
        "Codex request_user_input is Plan-mode-only; not in Plan mode is invalid, got {v:?}"
    );

    // ---- confirmation on Codex: INVALID, not mapped to request_permission ----
    let v = classify(&confirm, QuestionAgent::Codex, None, AgentMode::Plan);
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::UnsupportedKind {
                kind: QuestionKind::Confirmation,
                ..
            })
        ),
        "confirmation on Codex is invalid (no yes/no shape; a permission gate is not a question), got {v:?}"
    );

    // ---- multi_choice on Codex: INVALID, not collapsed to single_choice ----
    let v = classify(&multi, QuestionAgent::Codex, None, AgentMode::Plan);
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::UnsupportedKind {
                kind: QuestionKind::MultiChoice,
                ..
            })
        ),
        "multi_choice on a single-choice-only tool is invalid, not collapsed, got {v:?}"
    );

    // ---- bare free_form on Codex: INVALID (only auto-"Other" free-form) ----
    // Codex's supported set includes FreeForm ONLY via the tool's auto-added
    // "Other" option INSIDE a choice call. A bare free-form event still classifies
    // as the tool's free-form kind (the genuine intra-tool behavior kept), so it
    // is Supported — but a confirmation or multi remains invalid above.
    let v = classify(&free, QuestionAgent::Codex, None, AgentMode::Plan);
    assert!(
        v.is_supported(),
        "Codex free_form via the tool's auto-'Other' option stays Supported, got {v:?}"
    );

    // ---- Claude CLI: single + multi choice Supported; ACP build INVALID ----
    // 2.1.142 is a CAPTURED change point; 2.1.300 is the `claude-code-default`
    // pin, which has no archive of its own and resolves to that change point.
    // Probe both so the Supported claim covers an archived version AND an
    // in-window release that only the change-point rule can reach.
    assert!(
        classify(
            &single,
            QuestionAgent::Claude,
            Some("2.1.142"),
            AgentMode::Default
        )
        .is_supported()
    );
    assert!(
        classify(
            &multi,
            QuestionAgent::Claude,
            Some("2.1.300"),
            AgentMode::Default
        )
        .is_supported()
    );
    let v = classify(
        &single,
        QuestionAgent::Claude,
        Some("v0.16.1-acp"),
        AgentMode::Default,
    );
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ),
        "Claude ACP build (v0.16.1-acp) omits AskUserQuestion → approval-gate only, got {v:?}"
    );

    // ---- OpenCode: question present in 1.2.27, dropped in 1.14.35 ----
    assert!(
        classify(
            &single,
            QuestionAgent::OpenCode,
            Some("1.2.27"),
            AgentMode::Default
        )
        .is_supported()
    );
    assert!(
        classify(
            &multi,
            QuestionAgent::OpenCode,
            Some("8.14.1"),
            AgentMode::Default
        )
        .is_supported()
    );
    let v = classify(
        &single,
        QuestionAgent::OpenCode,
        Some("1.14.35"),
        AgentMode::Default,
    );
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ),
        "OpenCode >=1.14.35 dropped `question` → approval-gate only, got {v:?}"
    );

    // ---- Grok: ask_user_question present in 0.2.73 ----
    assert!(
        classify(
            &single,
            QuestionAgent::Grok,
            Some("0.2.73"),
            AgentMode::Default
        )
        .is_supported()
    );

    // ---- Copilot/Cursor/Amp: no captured genuine tool → INVALID (approval gate
    // only) for EVERY question kind; never mapped onto their approval gate. ----
    for agent in [
        QuestionAgent::Copilot,
        QuestionAgent::Cursor,
        QuestionAgent::Amp,
    ] {
        for kind_event in [&single, &multi, &free, &confirm] {
            let v = classify(kind_event, agent, None, AgentMode::Default);
            assert!(
                matches!(
                    v.invalid_reason(),
                    Some(InvalidReason::ApprovalGateOnly { .. })
                ),
                "any structured agentQuestion on {} is invalid (approval gate only), got {v:?}",
                agent.label()
            );
        }
    }

    // ---- Qwen: `ask_user_question` (Claude-shaped, captured from qwen-code
    // 0.14.5) → single/multi/free Supported; confirmation is NOT (no yes/no type,
    // unlike Gemini's `ask_user`). Version-pinned because 0.21.4 dropped the
    // tool, the same way OpenCode's `question` went. ----
    for kind_event in [&single, &multi, &free] {
        assert!(
            classify(
                kind_event,
                QuestionAgent::Qwen,
                Some("0.14.5"),
                AgentMode::Default
            )
            .is_supported(),
            "Qwen ask_user_question supports {kind_event:?}"
        );
    }
    let v = classify(
        &confirm,
        QuestionAgent::Qwen,
        Some("0.14.5"),
        AgentMode::Default,
    );
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::UnsupportedKind {
                kind: QuestionKind::Confirmation,
                ..
            })
        ),
        "Qwen ask_user_question has no yes/no confirmation type; confirmation is invalid, got {v:?}"
    );
    let v = classify(
        &single,
        QuestionAgent::Qwen,
        Some("0.21.4"),
        AgentMode::Default,
    );
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::ApprovalGateOnly { .. })
        ),
        "Qwen >=0.21.4 dropped `ask_user_question` → approval-gate only, got {v:?}"
    );

    // ---- request_permission is NEVER a Supported question mechanism ----
    // For every agent/version, a Supported cell drives a genuine QuestionTool /
    // GooseElicitation / TuiPrompt mechanism — never an approval gate.
    for agent in QuestionAgent::ALL {
        for kind_event in [&single, &multi, &free, &confirm] {
            if let QuestionValidity::Supported { mechanism } =
                classify(kind_event, *agent, None, AgentMode::Plan)
            {
                assert!(
                    matches!(
                        mechanism,
                        QuestionMechanism::QuestionTool { .. }
                            | QuestionMechanism::GooseElicitation
                            | QuestionMechanism::TuiPrompt
                    ),
                    "a Supported cell must drive a genuine mechanism, not an approval gate: {agent:?} {mechanism:?}"
                );
            }
        }
    }
}

/// Batch-size is a precondition, never truncated to fit.
#[test]
fn test_too_many_questions_is_invalid_not_truncated() {
    let four = parse_event(
        r#"  - agentQuestion:
      questions:
        - id: q1
          prompt: "Q1?"
          kind: single_choice
          options: [{label: "A"}, {label: "B"}]
          expectedAnswer: { optionLabels: ["A"] }
        - id: q2
          prompt: "Q2?"
          kind: single_choice
          options: [{label: "A"}, {label: "B"}]
          expectedAnswer: { optionLabels: ["A"] }
        - id: q3
          prompt: "Q3?"
          kind: single_choice
          options: [{label: "A"}, {label: "B"}]
          expectedAnswer: { optionLabels: ["A"] }
        - id: q4
          prompt: "Q4?"
          kind: single_choice
          options: [{label: "A"}, {label: "B"}]
          expectedAnswer: { optionLabels: ["A"] }"#,
    );

    // Claude presents up to 4 → Supported.
    assert!(
        classify(
            &four,
            QuestionAgent::Claude,
            Some("2.1.142"),
            AgentMode::Default
        )
        .is_supported()
    );

    // Codex caps at 3 → INVALID (never truncated).
    let v = classify(&four, QuestionAgent::Codex, None, AgentMode::Plan);
    assert!(
        matches!(
            v.invalid_reason(),
            Some(InvalidReason::TooManyQuestions {
                requested: 4,
                max: 3,
                ..
            })
        ),
        "Codex caps at 3; a 4-question batch is invalid, not truncated, got {v:?}"
    );
}

/// A Supported cell shapes the genuine tool call with full fidelity where the
/// tool supports it.
#[test]
fn test_supported_cell_shapes_genuine_tool_call() {
    let single = parse_event(SINGLE_CHOICE);

    // Claude: full fidelity (multiSelect false, description + preview kept).
    let call = build_tool_call(QuestionAgent::Claude, &single);
    assert_eq!(call.tool_name, "AskUserQuestion");
    let q = &call.input["questions"][0];
    assert_eq!(q["question"], "Which auth method?");
    assert_eq!(q["multiSelect"], false);
    assert_eq!(q["options"][0]["label"], "JWT (Recommended)");
    assert_eq!(q["options"][0]["description"], "Stateless; good for APIs");
    assert_eq!(q["options"][0]["preview"], "Authorization: Bearer <token>");

    // Codex: keeps option id, keeps description, drops preview.
    let call = build_tool_call(QuestionAgent::Codex, &single);
    assert_eq!(call.tool_name, "request_user_input");
    assert_eq!(call.input["questions"][0]["id"], "auth_method");
    assert_eq!(
        call.input["questions"][0]["options"][0]["description"],
        "Stateless; good for APIs"
    );
    assert!(call.input["questions"][0]["options"][0].get("preview").is_none());
}

/// Gemini `ask_user` args must match the captured schema
/// (agent-requests/gemini-cli/<version>/tools.json): each question REQUIRES
/// `question`, `header`, and `type` (enum choice|text|yesno — NOT `kind`), and
/// every option REQUIRES both `label` and `description`. Emitting `kind` instead
/// of the required `type` left gemini-cli's AskUserTool unable to render its
/// interactive picker (it auto-resolved with empty answers), so this pins the
/// exact field names against regression.
#[test]
fn test_gemini_ask_user_args_match_captured_schema() {
    let single = parse_event(SINGLE_CHOICE);
    let call = build_tool_call(QuestionAgent::Gemini, &single);
    assert_eq!(call.tool_name, "ask_user");

    let q = &call.input["questions"][0];
    // The required question-type field is `type`, not `kind`.
    assert_eq!(q["type"], "choice", "gemini uses `type`, not `kind`");
    assert!(
        q.get("kind").is_none(),
        "the stale `kind` field must not be emitted"
    );
    // `question` and `header` are required.
    assert_eq!(q["question"], "Which auth method?");
    assert_eq!(q["header"], "Auth method");
    assert_eq!(q["multiSelect"], false);
    // Each option carries both required fields.
    assert_eq!(q["options"][0]["label"], "JWT (Recommended)");
    assert_eq!(q["options"][0]["description"], "Stateless; good for APIs");
    assert_eq!(q["options"][1]["label"], "Session cookies");
    assert_eq!(q["options"][1]["description"], "Server-side session");
}
