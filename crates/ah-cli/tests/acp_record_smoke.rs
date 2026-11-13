// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Smoke tests for ACP client recording and json-normalized output against the
//! `acp_terminal` scenario. We read the scenario file with `ah-scenario-format`
//! and assert that the described events surface in both the recorded `.ahr`
//! and the json-normalized SessionEvent stream.
//!
//! Every `ah` runs in a `ScratchWorld` of its test's own (scratch home
//! directories and a private daemon namespace): `ah tui acp-client` is a
//! terminal UI, which logs to the per-user log directory unless told
//! otherwise, and nothing a test runs may write the developer's home.

use ah_core::task_manager::SessionEvent;
use ah_process_output::ReliableOutput;
use ah_recorder::replay::{InterleavedItem, create_branch_points};
use ah_scenario_format::{ContentBlock, InputContent, Scenario, TimelineEvent};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use scratch_home::ScratchWorld;

fn load_expectations(
    scenario_path: &PathBuf,
) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let data = fs::read_to_string(scenario_path)
        .unwrap_or_else(|e| panic!("read scenario {:?}: {}", scenario_path, e));
    let scenario: Scenario = serde_yaml::from_str(&data)
        .unwrap_or_else(|e| panic!("parse scenario {:?}: {}", scenario_path, e));

    let mut user_inputs = Vec::new();
    let mut tool_names = Vec::new();
    let mut assistant_texts = Vec::new();
    let mut terminal_snippets = Vec::new();

    for tagged in &scenario.timeline {
        match &tagged.event {
            TimelineEvent::UserInputs {
                user_inputs: inputs,
                ..
            } => {
                for input in inputs {
                    if let InputContent::Text(t) = &input.input {
                        user_inputs.push(t.clone());
                    }
                }
            }
            TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                tool_names.push(agent_tool_use.tool_name.clone());
                if let Some(cmd_val) = agent_tool_use.args.get("cmd") {
                    if let Some(s) = cmd_val.as_str() {
                        terminal_snippets.push(s.replace("\\n", "\n"));
                    }
                }
            }
            TimelineEvent::LlmResponse { llm_response, .. } => {
                for el in llm_response {
                    if let ah_scenario_format::ResponseElement::Assistant { assistant } = el {
                        for step in assistant {
                            match &step.content {
                                ContentBlock::Text(t) => assistant_texts.push(t.clone()),
                                ContentBlock::Rich(
                                    ah_scenario_format::RichContentBlock::Text { text, .. },
                                ) => assistant_texts.push(text.clone()),
                                _ => {}
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    (user_inputs, tool_names, assistant_texts, terminal_snippets)
}

fn parse_task_events_from_stdout(stdout: &str) -> Vec<SessionEvent> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<SessionEvent>(line).ok())
        .collect()
}

fn parse_json_values_from_stdout(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn has_tool_use_event(events: &[SessionEvent], json_lines: &[Value], expected_tool: &str) -> bool {
    events.iter().any(
        |ev| matches!(ev, SessionEvent::ToolUse { tool_name, .. } if tool_name == expected_tool),
    ) || json_lines.iter().any(|val| {
        val.get("type").and_then(|v| v.as_str()) == Some("tool_use")
            && val.get("tool_name").and_then(|v| v.as_str()) == Some(expected_tool)
    })
}

fn suppress_shim_diagnostics(cmd: &mut Command) -> &mut Command {
    cmd.env("AH_CMDTRACE_LOG", "0").env("STACKABLE_HOOKS_LOG", "0")
}

/// Tests ACP recording captures terminal commands from scenario.
#[test]
fn acp_recording_captures_terminal_output() {
    // On Windows, the passthrough recorder bypasses the PTY entirely (spawns
    // the child directly with inherited stdio) and does NOT write an .ahr
    // recording file. This test requires the PTY-based recording path.
    if cfg!(windows) {
        return;
    }

    #[allow(deprecated)]
    let ah_bin = assert_cmd::cargo::cargo_bin("ah");
    #[allow(deprecated)]
    let mock_agent_bin = assert_cmd::cargo::cargo_bin("mock-agent");
    let scenario = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/terminal/acp_terminal.yaml")
        .canonicalize()
        .expect("canonicalize scenario path");
    assert!(scenario.exists(), "scenario file missing: {:?}", scenario);

    let (_expected_inputs, expected_tools, expected_assistant, expected_term) =
        load_expectations(&scenario);

    let world = ScratchWorld::new("ah-ars-").expect("scratch world");
    let ahr_path = world.path().join("acp_record.ahr");

    let mut cmd = world.command(&ah_bin);
    suppress_shim_diagnostics(&mut cmd);
    cmd.arg("agent")
        .arg("record")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--headless")
        .arg("--session-id")
        .arg("acp-record-smoke")
        .arg("--")
        .arg(&ah_bin)
        .arg("tui")
        .arg("acp-client")
        .arg("--acp-agent-cmd")
        .arg(format!(
            "{} --disable-follower --scenario {}",
            mock_agent_bin.display(),
            scenario.to_string_lossy()
        ))
        .arg("--prompt")
        .arg("Run a terminal command")
        .env("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "15000");

    let output = cmd.reliable_output().expect("failed to run recorder");
    if !output.status.success() {
        panic!(
            "acp recording command failed\nstatus: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert!(
        ahr_path.exists(),
        "recording file was not created at {:?}",
        ahr_path
    );

    let interleaved =
        create_branch_points(ahr_path.clone(), Option::<PathBuf>::None).expect("replay recording");
    let joined = interleaved
        .items
        .iter()
        .filter_map(|item| match item {
            InterleavedItem::Line(line) => Some(line.trim().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    // Remove both \\n (JSON-escaped backslash-n) and \n (literal backslash-n) from the recording,
    // then collapse whitespace. The recording contains JSON with double-escaped sequences.
    let joined_nowhitespace: String =
        joined.replace("\\\\n", "").replace("\\n", "").split_whitespace().collect();

    for snippet in expected_term {
        // The snippet may contain actual newlines (from .replace("\\n", "\n") in load_expectations)
        // or backslash-n sequences. Remove both and collapse whitespace.
        let needle: String =
            snippet.replace("\\n", "").replace('\n', "").split_whitespace().collect();
        assert!(
            joined_nowhitespace.contains(&needle),
            "recorded AHR missing expected terminal snippet {:?}; snapshot:\n{}",
            snippet,
            joined
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let task_events = parse_task_events_from_stdout(&stdout);
    let json_lines = parse_json_values_from_stdout(&stdout);
    for tool in expected_tools {
        assert!(
            has_tool_use_event(&task_events, &json_lines, &tool),
            "expected ToolUse for {tool} in json-normalized stream\n\
             Received {} typed events and {} raw JSON values\n\n\
             Raw stdout:\n{}",
            task_events.len(),
            json_lines.len(),
            stdout
        );
    }
    for thought in expected_assistant {
        // Check for either Thought events (from AgentThoughtChunk) or Log events (from AgentMessageChunk).
        let found = task_events.iter().any(|ev| {
            matches!(ev, SessionEvent::Thought { thought: t, .. } if t.contains(&thought))
                || matches!(ev, SessionEvent::Log { message, .. } if message.contains(&thought))
        });
        assert!(
            found,
            "expected assistant content containing {:?} in json-normalized stream (as Thought or Log)",
            thought
        );
    }
}

/// Tests JSON-normalized output emits expected SessionEvents.
#[test]
fn acp_json_normalized_emits_events() {
    #[allow(deprecated)]
    let ah_bin = assert_cmd::cargo::cargo_bin("ah");
    #[allow(deprecated)]
    let mock_agent_bin = assert_cmd::cargo::cargo_bin("mock-agent");
    let scenario = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/terminal/acp_terminal.yaml")
        .canonicalize()
        .expect("canonicalize scenario path");

    let (expected_inputs, expected_tools, expected_assistant, _) = load_expectations(&scenario);

    let world = ScratchWorld::new("ah-ars-").expect("scratch world");
    let mut cmd = world.command(&ah_bin);
    suppress_shim_diagnostics(&mut cmd);
    let output = cmd
        .arg("tui")
        .arg("acp-client")
        .arg("--acp-agent-cmd")
        .arg(format!(
            "{} --disable-follower --scenario {}",
            mock_agent_bin.display(),
            scenario.to_string_lossy()
        ))
        .arg("--prompt")
        .arg("Run a terminal command")
        .env("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "15000")
        .reliable_output()
        .expect("failed to run ah agent start");

    assert!(
        output.status.success(),
        "json-normalized run failed: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json_lines = parse_json_values_from_stdout(&stdout);

    assert!(
        !json_lines.is_empty(),
        "json-normalized output did not contain any JSON lines; stdout was:\n{}",
        stdout
    );

    // Parse into SessionEvents for structure-aware checks.
    let events = parse_task_events_from_stdout(&stdout);

    let stderr = String::from_utf8_lossy(&output.stderr);

    for input in expected_inputs {
        assert!(
            events.iter().any(
                |ev| matches!(ev, SessionEvent::UserInput { content, .. } if content.contains(&input))
            ),
            "expected user input {:?} in SessionEvent stream\n\
             Received {} events:\n{}\n\n\
             Raw stdout:\n{}\n\n\
             Raw stderr:\n{}",
            input,
            events.len(),
            events.iter().map(|e| format!("  - {:?}", e)).collect::<Vec<_>>().join("\n"),
            stdout,
            stderr
        );
    }
    for tool in expected_tools {
        assert!(
            has_tool_use_event(&events, &json_lines, &tool),
            "expected ToolUse for {tool} in SessionEvent stream"
        );
    }
    for thought in expected_assistant {
        // Check for either Thought events (from AgentThoughtChunk) or Log events (from AgentMessageChunk).
        // The ACP protocol distinguishes between internal reasoning (thought) and visible response (message),
        // but for test purposes we accept either format for assistant content.
        let found = events.iter().any(|ev| {
            matches!(ev, SessionEvent::Thought { thought: t, .. } if t.contains(&thought))
                || matches!(ev, SessionEvent::Log { message, .. } if message.contains(&thought))
        });
        assert!(
            found,
            "expected assistant content containing {:?} in SessionEvent stream (as Thought or Log)\n\
             Received {} events:\n{}\n\n\
             Raw stdout:\n{}\n\n\
             Raw stderr:\n{}",
            thought,
            events.len(),
            events.iter().map(|e| format!("  - {:?}", e)).collect::<Vec<_>>().join("\n"),
            stdout,
            stderr
        );
    }
}
