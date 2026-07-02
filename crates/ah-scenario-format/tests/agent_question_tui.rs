// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI question-model tests (Agent-Question-Automation M1): for each agent's
//! golden screen fixture, the recognizer detects the on-screen question from the
//! vt100 screen model, and the driver computes the correct keystrokes for the
//! `expectedAnswer` (free-form / choice / confirmation), re-reading the screen to
//! confirm each input landed.
//!
//! No live agent is launched — the goldens under `golden-screens/` are captured
//! terminal frames (faithfully constructed from each agent's documented /
//! source-verified on-screen format; see `golden-screens/README.md`). Detection
//! is over the settled screen; nothing is faked.
//!
//! @tag scenario-format
//! @tag agent-question
//! @spec specs/Public/Agent-Question-Automation.md

use std::path::PathBuf;

use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::tui::{
    Keystroke, QuestionDriver, RecognizedKind, drive, keystrokes_to_bytes, recognize,
};
use ah_scenario_format::{AgentQuestionData, Scenario};
use vt100::Parser;

/// Load a golden screen fixture into a settled 24x80 vt100 screen.
fn golden_parser(name: &str) -> Parser {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden-screens")
        .join(format!("{name}.screen"));
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("read golden {}: {e}", path.display()));
    let mut parser = Parser::new(24, 80, 0);
    // Terminals expect CRLF line endings; the golden files use LF.
    let crlf = bytes
        .iter()
        .flat_map(|&b| {
            if b == b'\n' {
                vec![b'\r', b'\n']
            } else {
                vec![b]
            }
        })
        .collect::<Vec<u8>>();
    parser.process(&crlf);
    parser
}

/// Parse the single-question `agentQuestion` in an inline scenario body.
fn parse_question(timeline_body: &str) -> AgentQuestionData {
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

/// This is the M1 verification test `test_tui_question_recognizer_detects_and_drives`.
///
/// @tag agent-question
/// @spec specs/Public/Agent-Question-Automation.md
#[test]
fn test_tui_question_recognizer_detects_and_drives() {
    codex_single_choice();
    claude_single_choice();
    claude_multi_choice();
    cline_single_choice();
    gemini_multi_choice();
    aider_confirmation();
    aider_free_form();
}

/// Codex numbered list: cursor starts on option 2 (`Session cookies`); the
/// expected answer selects `jwt` (option 1) → one Up + Enter.
fn codex_single_choice() {
    let parser = golden_parser("codex_single_choice");
    let recognized =
        recognize(QuestionAgent::Codex, parser.screen()).expect("codex question detected");
    assert_eq!(recognized.agent, QuestionAgent::Codex);
    assert_eq!(recognized.prompt, "Which auth method?");
    match &recognized.kind {
        RecognizedKind::Choice {
            options,
            multi_select,
        } => {
            assert!(!multi_select);
            assert_eq!(options.len(), 2);
            assert_eq!(options[0].label, "JWT (Recommended)");
            assert_eq!(options[1].label, "Session cookies");
            // The cursor `›` is on option 2.
            assert_eq!(recognized.focused_index(), Some(1));
        }
        other => panic!("expected choice, got {other:?}"),
    }

    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - id: auth_method
          prompt: "Which auth method?"
          kind: single_choice
          options:
            - id: jwt
              label: "JWT (Recommended)"
            - id: session
              label: "Session cookies"
          expectedAnswer:
            optionIds: [jwt]"#,
    );
    let keystrokes = drive(&recognized, &question.questions[0]);
    assert_eq!(keystrokes, vec![Keystroke::Up, Keystroke::Enter]);
    // The keystrokes serialize to the PTY bytes the recorder injects.
    assert_eq!(keystrokes_to_bytes(&keystrokes), b"\x1b[A\r");

    // Re-read step (spec §Robustness: no blind sequences): after injecting the
    // `Up`, the driver re-reads the updated screen and confirms the focus cursor
    // landed on option 1 before pressing Enter.
    let driver = QuestionDriver::new(QuestionAgent::Codex);
    let after = golden_parser("codex_single_choice_after_up");
    assert!(
        driver.confirm_landed(after.screen(), 0),
        "focus should have advanced to option 1 after Up"
    );
    // And it must NOT falsely confirm against the pre-keystroke screen.
    assert!(!driver.confirm_landed(parser.screen(), 0));
}

/// Claude single-select: cursor already on `JWT (Recommended)` → just Enter.
fn claude_single_choice() {
    let parser = golden_parser("claude_single_choice");
    let recognized =
        recognize(QuestionAgent::Claude, parser.screen()).expect("claude question detected");
    assert_eq!(recognized.prompt, "Which auth method?");
    match &recognized.kind {
        RecognizedKind::Choice {
            options,
            multi_select,
        } => {
            assert!(!multi_select);
            // JWT, Session cookies, Other (auto).
            assert_eq!(options.len(), 3);
            assert_eq!(recognized.focused_index(), Some(0));
        }
        other => panic!("expected choice, got {other:?}"),
    }
    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which auth method?"
          kind: single_choice
          options:
            - label: "JWT (Recommended)"
            - label: "Session cookies"
          expectedAnswer:
            optionLabels: ["JWT (Recommended)"]"#,
    );
    let keystrokes = drive(&recognized, &question.questions[0]);
    assert_eq!(keystrokes, vec![Keystroke::Enter]);
}

/// Claude multi-select: fresh list (cursor on Rust). Expected answer selects
/// Rust + TypeScript → Space (toggle Rust) + Down + Space (toggle TypeScript) + Enter.
fn claude_multi_choice() {
    let parser = golden_parser("claude_multi_choice");
    let recognized =
        recognize(QuestionAgent::Claude, parser.screen()).expect("claude multi question detected");
    match &recognized.kind {
        RecognizedKind::Choice {
            options,
            multi_select,
        } => {
            assert!(
                multi_select,
                "the multiSelect hint should flip on multi-select"
            );
            assert_eq!(options.len(), 3);
        }
        other => panic!("expected choice, got {other:?}"),
    }
    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which languages should we support?"
          kind: multi_choice
          options:
            - label: "Rust"
            - label: "TypeScript"
            - label: "Python"
          expectedAnswer:
            optionLabels: ["Rust", "TypeScript"]"#,
    );
    let keystrokes = drive(&recognized, &question.questions[0]);
    assert_eq!(
        keystrokes,
        vec![
            Keystroke::Space, // toggle Rust (cursor already there)
            Keystroke::Down,  // move to TypeScript
            Keystroke::Space, // toggle TypeScript
            Keystroke::Enter, // submit
        ]
    );
}

/// Cline numbered list, cursor on option 1 (`JWT`); expected answer selects
/// `Session cookies` (option 2) → one Down + Enter.
fn cline_single_choice() {
    let parser = golden_parser("cline_single_choice");
    let recognized =
        recognize(QuestionAgent::Cline, parser.screen()).expect("cline question detected");
    assert_eq!(recognized.prompt, "Which auth method?");
    assert_eq!(recognized.focused_index(), Some(0));
    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which auth method?"
          kind: single_choice
          options:
            - label: "JWT"
            - label: "Session cookies"
          expectedAnswer:
            optionLabels: ["Session cookies"]"#,
    );
    let keystrokes = drive(&recognized, &question.questions[0]);
    assert_eq!(keystrokes, vec![Keystroke::Down, Keystroke::Enter]);
}

/// Gemini checkbox list, all unchecked, focus on Rust; expected answer selects
/// Rust + TypeScript.
fn gemini_multi_choice() {
    let parser = golden_parser("gemini_multi_choice");
    let recognized =
        recognize(QuestionAgent::Gemini, parser.screen()).expect("gemini question detected");
    match &recognized.kind {
        RecognizedKind::Choice {
            options,
            multi_select,
        } => {
            assert!(multi_select, "checkbox list is multi-select");
            assert_eq!(options.len(), 3);
            assert!(
                recognized.selected_indices().is_empty(),
                "fresh list is unchecked"
            );
            assert_eq!(recognized.focused_index(), Some(0));
        }
        other => panic!("expected choice, got {other:?}"),
    }
    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which languages should we support?"
          kind: multi_choice
          options:
            - label: "Rust"
            - label: "TypeScript"
            - label: "Python"
          expectedAnswer:
            optionLabels: ["Rust", "TypeScript"]"#,
    );
    let keystrokes = drive(&recognized, &question.questions[0]);
    assert_eq!(
        keystrokes,
        vec![
            Keystroke::Space,
            Keystroke::Down,
            Keystroke::Space,
            Keystroke::Enter,
        ]
    );
}

/// Aider confirmation prompt, `confirm: false` → type `n` + Enter.
fn aider_confirmation() {
    let parser = golden_parser("aider_confirmation");
    let driver = QuestionDriver::new(QuestionAgent::Aider);
    let recognized = driver.detect(parser.screen()).expect("aider confirm detected");
    assert_eq!(recognized.kind, RecognizedKind::Confirmation);
    assert!(recognized.prompt.contains("Commit the changes"));
    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - prompt: "Commit the changes to git?"
          kind: confirmation
          expectedAnswer:
            confirm: false"#,
    );
    let keystrokes = driver.keystrokes(&recognized, &question.questions[0]);
    assert_eq!(
        keystrokes,
        vec![Keystroke::Type("n".into()), Keystroke::Enter]
    );
    assert_eq!(keystrokes_to_bytes(&keystrokes), b"n\r");
}

/// Aider free-form prompt → type the text + Enter.
fn aider_free_form() {
    let parser = golden_parser("aider_free_form");
    let recognized =
        recognize(QuestionAgent::Aider, parser.screen()).expect("aider free-form detected");
    assert_eq!(recognized.kind, RecognizedKind::FreeForm);
    let question = parse_question(
        r#"  - agentQuestion:
      questions:
        - prompt: "What should the service be named?"
          kind: free_form
          expectedAnswer:
            text: "billing-api""#,
    );
    let keystrokes = drive(&recognized, &question.questions[0]);
    assert_eq!(
        keystrokes,
        vec![Keystroke::Type("billing-api".into()), Keystroke::Enter]
    );
}
