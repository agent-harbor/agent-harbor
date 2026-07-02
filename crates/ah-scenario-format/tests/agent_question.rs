// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parse + validate tests for the `agentQuestion` timeline event
//! (Agent-Question-Automation M0).
//!
//! @tag scenario-format
//! @spec specs/Public/Agent-Question-Automation.md

use ah_scenario_format::Scenario;

/// Parse a scenario from an inline YAML body wrapped in the minimal envelope,
/// then run the same full validation the loader runs at load time.
fn parse_and_validate(timeline_body: &str) -> Result<Scenario, String> {
    let yaml = format!("name: agent_question_test\ntimeline:\n{}\n", timeline_body);
    let scenario: Scenario =
        serde_yaml::from_str(&yaml).map_err(|e| format!("parse error: {e}"))?;
    scenario.validate_acp_requirements()?;
    Ok(scenario)
}

/// `agentQuestion` parses for each kind and is rejected when
/// `options`/`expectedAnswer` are malformed or missing, and when `answeredBy`
/// falls outside {human, manager}.
///
/// This is the M0 verification test `test_agent_question_event_parse_validate`.
///
/// @tag scenario-format
/// @spec specs/Public/Agent-Question-Automation.md
#[test]
fn test_agent_question_event_parse_validate() {
    // ---- Happy path: every kind parses + validates ----

    // free_form
    parse_and_validate(
        r#"  - agentQuestion:
      answeredBy: human
      questions:
        - prompt: "What should the service be named?"
          kind: free_form
          placeholder: "e.g. billing-api"
          expectedAnswer:
            text: "billing-api""#,
    )
    .expect("free_form question should validate");

    // single_choice (answeredBy: manager, keyed by optionIds)
    parse_and_validate(
        r#"  - agentQuestion:
      answeredBy: manager
      timeoutMs: 30000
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
          expectedAnswer:
            optionIds: [jwt]"#,
    )
    .expect("single_choice question should validate");

    // multi_choice (keyed by optionLabels, several selected)
    parse_and_validate(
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
    )
    .expect("multi_choice question should validate");

    // confirmation
    parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Delete the staging database?"
          kind: confirmation
          expectedAnswer:
            confirm: false"#,
    )
    .expect("confirmation question should validate");

    // Multiple questions in one event (richest agents ask up to 4).
    parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which framework?"
          kind: single_choice
          options:
            - label: "Axum"
            - label: "Actix"
          expectedAnswer:
            optionLabels: ["Axum"]
        - prompt: "Enable telemetry?"
          kind: confirmation
          expectedAnswer:
            confirm: true"#,
    )
    .expect("multi-question event should validate");

    // ---- Rejection path: options missing for a choice kind ----
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which auth method?"
          kind: single_choice
          expectedAnswer:
            optionIds: [jwt]"#,
    )
    .expect_err("choice kind without options must be rejected");
    assert!(
        err.contains("requires 'options'"),
        "unexpected error: {err}"
    );

    // Empty options list for a choice kind is also rejected.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which auth method?"
          kind: single_choice
          options: []
          expectedAnswer:
            optionIds: [jwt]"#,
    )
    .expect_err("choice kind with empty options must be rejected");
    assert!(err.contains("empty"), "unexpected error: {err}");

    // options provided for a non-choice (free_form) kind is rejected.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "What name?"
          kind: free_form
          options:
            - label: "unexpected"
          expectedAnswer:
            text: "svc""#,
    )
    .expect_err("options on a free_form kind must be rejected");
    assert!(
        err.contains("does not take options"),
        "unexpected error: {err}"
    );

    // ---- Rejection path: expectedAnswer shape mismatched to kind ----

    // free_form with a choice-shaped answer.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "What name?"
          kind: free_form
          expectedAnswer:
            optionIds: [jwt]"#,
    )
    .expect_err("free_form with optionIds must be rejected");
    assert!(err.contains("free_form"), "unexpected error: {err}");

    // single_choice with a text answer.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which?"
          kind: single_choice
          options:
            - label: "A"
          expectedAnswer:
            text: "A""#,
    )
    .expect_err("single_choice with text answer must be rejected");
    assert!(err.contains("choice kind"), "unexpected error: {err}");

    // single_choice selecting more than one option.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which?"
          kind: single_choice
          options:
            - label: "A"
            - label: "B"
          expectedAnswer:
            optionLabels: ["A", "B"]"#,
    )
    .expect_err("single_choice selecting two options must be rejected");
    assert!(
        err.contains("single_choice but expectedAnswer selects 2"),
        "unexpected error: {err}"
    );

    // choice selecting an option that does not exist.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Which?"
          kind: single_choice
          options:
            - id: a
              label: "A"
          expectedAnswer:
            optionIds: [nonexistent]"#,
    )
    .expect_err("selecting a nonexistent option must be rejected");
    assert!(
        err.contains("not among the provided options"),
        "unexpected error: {err}"
    );

    // confirmation with a text answer.
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions:
        - prompt: "Proceed?"
          kind: confirmation
          expectedAnswer:
            text: "yes""#,
    )
    .expect_err("confirmation with text answer must be rejected");
    assert!(err.contains("confirmation"), "unexpected error: {err}");

    // ---- Rejection path: answeredBy outside {human, manager} ----
    let err = parse_and_validate(
        r#"  - agentQuestion:
      answeredBy: robot
      questions:
        - prompt: "Proceed?"
          kind: confirmation
          expectedAnswer:
            confirm: true"#,
    )
    .expect_err("answeredBy outside {human, manager} must be rejected");
    assert!(
        err.contains("parse error"),
        "answeredBy should be rejected at parse time: {err}"
    );

    // ---- Rejection path: no questions / too many questions ----
    let err = parse_and_validate(
        r#"  - agentQuestion:
      questions: []"#,
    )
    .expect_err("an event with no questions must be rejected");
    assert!(
        err.contains("at least one question"),
        "unexpected error: {err}"
    );
}
