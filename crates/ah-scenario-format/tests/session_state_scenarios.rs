// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M1: the session-state scenario files parse and validate
//! (specs/Scenario-Format.md § Session-state scenarios).

use std::path::PathBuf;

use ah_scenario_format::session_state::{
    ClaudeTranscript, SessionStateScenario, StepAction, TranscriptEntry, iso8601, parse_duration_ms,
};

fn scenario_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/scenarios/session-state")
}

/// The scenarios Session-Activity-States.md § Scenario Files requires.
const REQUIRED: &[&str] = &[
    "agent_exit_ends_its_tasks",
    "background_shell",
    "background_subagent_outlives_the_turn",
    "compaction_api_error_and_tool_interrupt",
    "fresh_session_is_idle",
    "late_transcript_line_after_stop",
    "local_command_and_interrupt",
    "monitor",
    "nested_subagents",
    "question_while_subagents_run",
    "queued_notifications",
    "scheduled_wakeup",
    "stop_hook_block_cap_ends_the_turn",
    "stop_hook_feedback_continues_the_turn",
    "subagent_finishes_and_resumes",
    "subagent_revived_by_send_message",
    "subagent_tool_use_during_a_question",
    "turn_end_with_nothing_running",
    "two_background_subagents",
    "unobservable_background_end",
];

#[test]
fn test_ni_m1_session_state_scenarios_load() {
    let scenarios = SessionStateScenario::load_dir(&scenario_dir()).expect("scenarios load");
    let names: Vec<&str> = scenarios.iter().map(|(stem, _)| stem.as_str()).collect();
    assert_eq!(names, REQUIRED, "the scenario set is the spec's table");
    for (stem, scenario) in &scenarios {
        assert_eq!(&scenario.name, stem, "a scenario's name is its file name");
        assert!(!scenario.steps.is_empty());
    }
}

#[test]
fn a_needs_input_that_contradicts_the_state_is_rejected() {
    let error = SessionStateScenario::from_yaml(
        "name: bad\nagent: claude-code\nsteps:\n  - hook: Stop\n    expect: { state: waiting_on_background, needsInput: true }\n",
    )
    .expect_err("contradiction");
    assert!(error.to_string().contains("contradicts"), "{error}");
}

#[test]
fn a_step_without_expect_or_with_an_unknown_action_is_rejected() {
    assert!(
        SessionStateScenario::from_yaml("name: bad\nagent: claude-code\nsteps:\n  - hook: Stop\n")
            .is_err()
    );
    assert!(
        SessionStateScenario::from_yaml(
            "name: bad\nagent: claude-code\nsteps:\n  - hok: Stop\n    expect: { state: working }\n"
        )
        .is_err()
    );
    assert!(
        SessionStateScenario::from_yaml(
            "name: bad\nagent: codex\nsteps:\n  - hook: Stop\n    expect: { state: working }\n"
        )
        .is_err()
    );
}

#[test]
fn durations_and_timestamps() {
    assert_eq!(parse_duration_ms("5s"), Some(5_000));
    assert_eq!(parse_duration_ms("31m"), Some(1_860_000));
    assert_eq!(parse_duration_ms("2h"), Some(7_200_000));
    assert_eq!(parse_duration_ms("250"), Some(250));
    assert_eq!(parse_duration_ms("2d"), None);
    assert_eq!(parse_duration_ms("m"), None);
    assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso8601(1_793_570_580_123), "2026-11-01T22:03:00.123Z");
    assert_eq!(iso8601(951_782_400_000), "2000-02-29T00:00:00.000Z");
}

#[test]
fn transcript_lines_have_the_measured_claude_code_shapes() {
    let scenario = SessionStateScenario::from_file(&scenario_dir().join("nested_subagents.yaml"))
        .expect("loads");
    let mut transcript = ClaudeTranscript::default();
    let mut saw_sidechain_attachment = false;
    for step in &scenario.steps {
        let StepAction::Transcript(step) = &step.action else {
            continue;
        };
        let lines = transcript.lines(&step.entry, step.in_agent.as_deref(), 1_000);
        match &step.entry {
            TranscriptEntry::AsyncAgentLaunched { agent_id, .. } => {
                assert_eq!(lines[1]["toolUseResult"]["status"], "async_launched");
                assert_eq!(lines[1]["toolUseResult"]["agentId"], agent_id.as_str());
            }
            TranscriptEntry::TaskNotification { task_id, .. } if step.in_agent.is_some() => {
                assert_eq!(lines[0]["attachment"]["type"], "queued_command");
                assert!(
                    lines[0]["attachment"]["prompt"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("<task-id>{task_id}</task-id>"))
                );
                saw_sidechain_attachment = true;
            }
            TranscriptEntry::TaskNotification { .. } => {
                assert_eq!(lines[0]["type"], "queue-operation");
                assert_eq!(lines[0]["operation"], "enqueue");
            }
            TranscriptEntry::BackgroundCommand { task_id, .. } => {
                assert_eq!(
                    lines[1]["toolUseResult"]["backgroundTaskId"],
                    task_id.as_str()
                );
            }
            _ => {}
        }
    }
    assert!(saw_sidechain_attachment);
}
