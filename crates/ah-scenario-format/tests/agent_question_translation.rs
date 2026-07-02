// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-agent translation tests for the `agentQuestion` event
//! (Agent-Question-Automation M1).
//!
//! These assert that the agent-agnostic event maps to the correct per-agent
//! question mechanism (tool call / elicitation / permission / chat text / TUI)
//! and that unsupported capabilities are degraded — recorded so the "right thing
//! per agent" is pinned. No real agent is launched: [`translate`] is a pure
//! function over the parsed event; the only mocked boundary in the layers that
//! consume it is the LLM/network.
//!
//! @tag scenario-format
//! @tag agent-question
//! @spec specs/Public/Agent-Question-Automation.md

use ah_scenario_format::agent_question::{
    AnswerTransport, Capability, QuestionAgent, QuestionMechanism, StructuredAnswer, build_answer,
    translate,
};
use ah_scenario_format::{AgentQuestionData, Scenario};

/// Parse an `agentQuestion` timeline body and return its event data (running the
/// same full validation the loader runs).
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

/// A rich single-select question with description, preview and a recommendation.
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

/// A multi-select question (only Claude/Gemini keep multi-select).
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

/// A free-form question.
const FREE_FORM: &str = r#"  - agentQuestion:
      questions:
        - prompt: "What should the service be named?"
          kind: free_form
          placeholder: "e.g. billing-api"
          expectedAnswer:
            text: "billing-api""#;

/// A confirmation question.
const CONFIRMATION: &str = r#"  - agentQuestion:
      questions:
        - prompt: "Delete the staging database?"
          kind: confirmation
          expectedAnswer:
            confirm: false"#;

/// This is the M1 verification test `test_agent_question_translation_per_agent`.
///
/// @tag agent-question
/// @spec specs/Public/Agent-Question-Automation.md
#[test]
fn test_agent_question_translation_per_agent() {
    let single = parse_event(SINGLE_CHOICE);
    let multi = parse_event(MULTI_CHOICE);
    let free = parse_event(FREE_FORM);
    let confirm = parse_event(CONFIRMATION);

    // ---- Claude: full fidelity (multi-select, description, preview, header) ----
    let t = translate(QuestionAgent::Claude, &single);
    assert_eq!(t.transport, AnswerTransport::ToolResult);
    assert!(
        !t.is_degraded(),
        "Claude should not degrade a single_choice: {:?}",
        t.degradations
    );
    match &t.mechanism {
        QuestionMechanism::ToolCall { tool_name, input } => {
            assert_eq!(*tool_name, "AskUserQuestion");
            let q = &input["questions"][0];
            assert_eq!(q["question"], "Which auth method?");
            assert_eq!(q["header"], "Auth method");
            assert_eq!(q["multiSelect"], false);
            // preview + description preserved; recommendation applied to the label.
            assert_eq!(q["options"][0]["label"], "JWT (Recommended)");
            assert_eq!(q["options"][0]["description"], "Stateless; good for APIs");
            assert_eq!(q["options"][0]["preview"], "Authorization: Bearer <token>");
        }
        other => panic!("Claude should map to a tool call, got {other:?}"),
    }
    // Claude keeps multi-select.
    let tm = translate(QuestionAgent::Claude, &multi);
    assert!(!tm.degraded(Capability::MultiSelect));
    match &tm.mechanism {
        QuestionMechanism::ToolCall { input, .. } => {
            assert_eq!(input["questions"][0]["multiSelect"], true);
        }
        other => panic!("expected tool call, got {other:?}"),
    }
    // Claude answer: keyed by question text, multi-select is a list.
    match build_answer(&tm, &multi) {
        StructuredAnswer::ToolResult(v) => {
            assert_eq!(
                v["answers"]["Which languages should we support?"],
                serde_json::json!(["Rust", "TypeScript"])
            );
        }
        other => panic!("expected tool result, got {other:?}"),
    }

    // ---- Gemini: full except preview dropped; keeps multi-select + descriptions ----
    let g = translate(QuestionAgent::Gemini, &single);
    assert!(g.degraded(Capability::Preview), "Gemini drops preview");
    assert!(!g.degraded(Capability::OptionDescription));
    match &g.mechanism {
        QuestionMechanism::ToolCall { tool_name, input } => {
            assert_eq!(*tool_name, "ask_user");
            assert_eq!(input["questions"][0]["kind"], "choice");
            assert!(input["questions"][0]["options"][0].get("preview").is_none());
            assert_eq!(
                input["questions"][0]["options"][0]["description"],
                "Stateless; good for APIs"
            );
        }
        other => panic!("Gemini should map to ask_user, got {other:?}"),
    }
    assert!(!translate(QuestionAgent::Gemini, &multi).degraded(Capability::MultiSelect));

    // ---- Codex: single-select only; preview dropped; uses option id ----
    let c = translate(QuestionAgent::Codex, &single);
    match &c.mechanism {
        QuestionMechanism::ToolCall { tool_name, input } => {
            assert_eq!(*tool_name, "request_user_input");
            assert_eq!(input["questions"][0]["id"], "auth_method");
            // description kept, preview dropped, no `preview` field emitted.
            assert_eq!(
                input["questions"][0]["options"][0]["description"],
                "Stateless; good for APIs"
            );
            assert!(input["questions"][0]["options"][0].get("preview").is_none());
        }
        other => panic!("Codex should map to request_user_input, got {other:?}"),
    }
    assert!(c.degraded(Capability::Preview));
    // Multi-select collapses to single-select on Codex.
    let cm = translate(QuestionAgent::Codex, &multi);
    assert!(cm.degraded(Capability::MultiSelect));
    // Codex answer keyed by id.
    match build_answer(&c, &single) {
        StructuredAnswer::ToolResult(v) => {
            assert_eq!(v["answers"]["auth_method"], "JWT (Recommended)")
        }
        other => panic!("expected tool result, got {other:?}"),
    }

    // ---- Cline: bare-string options; single question; no descriptions/preview ----
    let cl = translate(QuestionAgent::Cline, &single);
    assert!(cl.degraded(Capability::OptionDescription));
    assert!(cl.degraded(Capability::Preview));
    match &cl.mechanism {
        QuestionMechanism::ToolCall { tool_name, input } => {
            assert_eq!(*tool_name, "ask_followup_question");
            // options are bare strings.
            assert_eq!(input["options"][0], "JWT (Recommended)");
            assert!(input["options"][0].is_string());
        }
        other => panic!("Cline should map to ask_followup_question, got {other:?}"),
    }
    // Cline collapses multi-select.
    assert!(translate(QuestionAgent::Cline, &multi).degraded(Capability::MultiSelect));

    // ---- Goose: elicitation schema for choice; tool-confirmation for confirmation ----
    let gs = translate(QuestionAgent::Goose, &single);
    assert!(
        gs.degraded(Capability::OptionDescription),
        "Goose enum drops descriptions"
    );
    match &gs.mechanism {
        QuestionMechanism::GooseElicitation {
            requested_schema,
            is_confirmation,
        } => {
            assert!(!is_confirmation);
            let prop = &requested_schema["properties"]["auth_method"];
            assert_eq!(prop["type"], "string");
            assert_eq!(
                prop["enum"],
                serde_json::json!(["JWT (Recommended)", "Session cookies"])
            );
        }
        other => panic!("Goose choice should map to elicitation, got {other:?}"),
    }
    let gc = translate(QuestionAgent::Goose, &confirm);
    match &gc.mechanism {
        QuestionMechanism::GooseElicitation {
            is_confirmation, ..
        } => assert!(is_confirmation),
        other => panic!("Goose confirmation should map to tool-confirmation, got {other:?}"),
    }
    assert_eq!(gc.transport, AnswerTransport::Permission);

    // ---- Continue / OpenCode: confirmation → policy gate; choice → chat text ----
    for agent in [QuestionAgent::Continue, QuestionAgent::OpenCode] {
        let conf = translate(agent, &confirm);
        match &conf.mechanism {
            QuestionMechanism::AcpPermission { options } => {
                assert!(options.iter().any(|o| o.kind == "reject_once"));
            }
            other => panic!("{agent:?} confirmation should be a policy gate, got {other:?}"),
        }
        // A confirmation-false answer selects reject_once.
        match build_answer(&conf, &confirm) {
            StructuredAnswer::Permission { option_id } => assert_eq!(option_id, "reject_once"),
            other => panic!("expected permission answer, got {other:?}"),
        }

        // Choice has no structured channel — collapses to chat text.
        let ch = translate(agent, &single);
        assert!(ch.degraded(Capability::StructuredChannel));
        match &ch.mechanism {
            QuestionMechanism::ChatText { prompt } => {
                assert!(prompt.contains("Which auth method?"));
                assert!(prompt.contains("JWT (Recommended)"));
            }
            other => panic!("{agent:?} choice should be chat text, got {other:?}"),
        }
        assert_eq!(ch.transport, AnswerTransport::ChatText);
        match build_answer(&ch, &single) {
            StructuredAnswer::ChatText(text) => assert_eq!(text, "JWT"),
            other => panic!("expected chat text answer, got {other:?}"),
        }
    }

    // ---- Aider: confirmation + free-form via TUI; choice degrades to TUI free-form ----
    let af = translate(QuestionAgent::Aider, &free);
    match &af.mechanism {
        QuestionMechanism::Tui { prompt } => assert!(prompt.contains("service be named")),
        other => panic!("Aider free-form should be TUI, got {other:?}"),
    }
    assert_eq!(af.transport, AnswerTransport::Tui);
    assert!(matches!(build_answer(&af, &free), StructuredAnswer::Tui));

    let ac = translate(QuestionAgent::Aider, &single);
    assert!(ac.degraded(Capability::StructuredChannel));
    assert!(matches!(ac.mechanism, QuestionMechanism::Tui { .. }));

    // ---- Multi-question truncation: Codex caps at 3, Cline at 1 ----
    let four = parse_event(
        r#"  - agentQuestion:
      questions:
        - prompt: "Q1?"
          kind: confirmation
          expectedAnswer: { confirm: true }
        - prompt: "Q2?"
          kind: confirmation
          expectedAnswer: { confirm: true }
        - prompt: "Q3?"
          kind: confirmation
          expectedAnswer: { confirm: true }
        - prompt: "Q4?"
          kind: confirmation
          expectedAnswer: { confirm: true }"#,
    );
    let claude4 = translate(QuestionAgent::Claude, &four);
    assert_eq!(claude4.questions.len(), 4, "Claude presents up to 4");
    assert!(!claude4.degraded(Capability::MultiQuestion));

    let codex4 = translate(QuestionAgent::Codex, &four);
    assert_eq!(codex4.questions.len(), 3, "Codex caps at 3 questions");
    assert!(codex4.degraded(Capability::MultiQuestion));

    let cline4 = translate(QuestionAgent::Cline, &four);
    assert_eq!(cline4.questions.len(), 1, "Cline asks a single question");
    assert!(cline4.degraded(Capability::MultiQuestion));
}
