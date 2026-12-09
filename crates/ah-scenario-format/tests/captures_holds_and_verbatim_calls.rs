// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scenario vocabulary for scripting a real agent whose turns depend on
//! what its tools answer (Scenario-Format.md, `agentToolUse` `verbatim` and
//! `capture`, the `llmResponse` element `hold`), at the level of the format and
//! its loader. What the mocked provider DOES with them (sending the call as
//! written, filling `${capture:…}` from the live request, holding the
//! delivery) is tested in `llm-api-proxy`'s scenario module.
//!
//! No mocks: each test writes a scenario file to a temporary directory and
//! loads it through the real `Scenario::from_file`.

use ah_scenario_format::{HoldData, ResponseElement, Scenario, TimelineEvent};

/// Write `yaml` to a fresh temporary file and load it as a scenario.
fn load(yaml: &str) -> Result<Scenario, String> {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("scenario.yaml");
    std::fs::write(&path, yaml).expect("write scenario");
    Scenario::from_file(&path).map_err(|error| error.to_string())
}

const VALID: &str = r#"
name: captures_and_holds
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Investigate'
  - agentToolUse:
      toolName: mcp__codetracer__exec_script
      toolCallId: call-0
      verbatim: true
      status: any
      args:
        script: 'print(1)'
      capture:
        FAULT_FILE: '(?m)^FAULT (\S+) \d+$'
        WHOLE: 'FAULT \S+'
  - agentToolUse:
      toolName: Write
      toolCallId: call-1
      verbatim: true
      args:
        file_path: '/reports/${capture:FAULT_FILE}.json'
        content: 'x'
  - llmResponse:
      - hold:
          ms: 1500
      - assistant:
          - relativeTime: 0
            content: 'held'
"#;

/// The three additions parse into the model, beside the fields that were
/// already there.
#[test]
fn verbatim_capture_and_hold_parse() {
    let scenario = load(VALID).expect("the scenario loads");
    let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &scenario.timeline[1].event else {
        panic!(
            "expected agentToolUse, got {:?}",
            scenario.timeline[1].event
        );
    };
    assert!(agent_tool_use.verbatim);
    assert_eq!(agent_tool_use.status.as_deref(), Some("any"));
    let capture = agent_tool_use.capture.as_ref().expect("capture parsed");
    assert_eq!(capture["FAULT_FILE"], r"(?m)^FAULT (\S+) \d+$");
    assert_eq!(capture.len(), 2);

    let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &scenario.timeline[2].event else {
        panic!("expected agentToolUse");
    };
    assert!(agent_tool_use.capture.is_none());

    let TimelineEvent::LlmResponse { llm_response, .. } = &scenario.timeline[3].event else {
        panic!("expected llmResponse");
    };
    let hold = llm_response.iter().find_map(|element| match element {
        ResponseElement::Hold { hold } => Some(*hold),
        _ => None,
    });
    assert_eq!(hold, Some(HoldData { ms: 1500 }));
    // The hold is its own element: the assistant text beside it is intact.
    assert!(
        llm_response
            .iter()
            .any(|element| matches!(element, ResponseElement::Assistant { .. }))
    );
}

/// A scenario written before these fields keeps its meaning: no `verbatim`
/// means `false`, no `capture` means none.
#[test]
fn omitted_fields_keep_the_old_meaning() {
    let scenario = load(
        r#"
name: plain
timeline:
  - agentToolUse:
      toolName: readFile
      args:
        path: 'a.txt'
"#,
    )
    .expect("the scenario loads");
    let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &scenario.timeline[0].event else {
        panic!("expected agentToolUse");
    };
    assert!(!agent_tool_use.verbatim);
    assert!(agent_tool_use.capture.is_none());
}

/// Each rule the loader enforces, broken once; the valid scenario above is
/// the control that shows the loader accepts what is not broken.
#[test]
fn the_loader_refuses_a_capture_or_hold_it_cannot_honour() {
    let cases = [
        (
            "a capture without a toolCallId",
            VALID.replace("      toolCallId: call-0\n", ""),
            "without a `toolCallId`",
        ),
        (
            "a regex that does not compile",
            VALID.replace(r"'(?m)^FAULT (\S+) \d+$'", "'FAULT ('"),
            "invalid regex",
        ),
        (
            "a name that is not an identifier",
            VALID.replace("FAULT_FILE: ", "FAULT-FILE: "),
            "is not an identifier",
        ),
        (
            "a name declared twice",
            VALID.replace(
                "        content: 'x'\n",
                "        content: 'x'\n      capture:\n        WHOLE: 'y'\n",
            ),
            "declared more than once",
        ),
        (
            "a zero hold",
            VALID.replace("ms: 1500", "ms: 0"),
            "hold` of 0 ms",
        ),
    ];
    load(VALID).expect("control: the unbroken scenario loads");
    for (what, yaml, expected) in cases {
        assert_ne!(yaml, VALID, "{what}: the case must change the scenario");
        let error = load(&yaml).expect_err(what);
        assert!(error.contains(expected), "{what}: {error}");
    }
}
