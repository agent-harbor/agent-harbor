// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end validation of the ACP client against `mock-agent` using the
//! `acp_round_trip` scenario. Covers json-normalized output and headless
//! recording to ensure milestone 1 parity.

use ah_core::task_manager::SessionEvent;
use ah_recorder::replay::{InterleavedItem, create_branch_points};
use ci_skip_tracker::skip_in_ci;
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn scenario_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../tests/scenarios/session/{name}.yaml"))
        .canonicalize()
        .unwrap_or_else(|e| panic!("canonicalize scenario {name}: {e}"))
}

/// Create a test-runs directory for a specific test, using the repo root's test-runs folder.
/// Returns the path to the created directory.
fn create_test_run_dir(test_name: &str) -> PathBuf {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root")
        .to_path_buf();
    let run_id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let test_run_dir = repo_root.join(format!("test-runs/{test_name}_{run_id}"));
    std::fs::create_dir_all(&test_run_dir).expect("create test-runs dir");
    test_run_dir
}

fn format_output_log(output: &Output, timeout: Option<Duration>) -> String {
    let mut log = String::new();
    if let Some(timeout) = timeout {
        log.push_str(&format!("timeout: {}s\n", timeout.as_secs()));
    }
    log.push_str(&format!("status: {}\n", output.status));
    log.push_str("stdout:\n");
    log.push_str(&String::from_utf8_lossy(&output.stdout));
    log.push_str("\nstderr:\n");
    log.push_str(&String::from_utf8_lossy(&output.stderr));
    log
}

fn write_output_log(log_path: &Path, output: &Output, timeout: Option<Duration>) {
    fs::write(log_path, format_output_log(output, timeout))
        .unwrap_or_else(|e| panic!("write log {}: {e}", log_path.display()));
}

fn collect_child_output(child: &mut Child, status: ExitStatus) -> Output {
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_end(&mut stdout).expect("read child stdout into log buffer");
    }

    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_end(&mut stderr).expect("read child stderr into log buffer");
    }

    Output {
        status,
        stdout,
        stderr,
    }
}

fn run_command_with_timeout(cmd: &mut Command, timeout: Duration, log_path: &Path) -> Output {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn command under timeout");
    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait().expect("poll child process") {
            Some(status) => {
                let output = collect_child_output(&mut child, status);
                write_output_log(log_path, &output, None);
                return output;
            }
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            None => {
                let _ = child.kill();
                let status = child.wait().expect("wait for killed child");
                let output = collect_child_output(&mut child, status);
                write_output_log(log_path, &output, Some(timeout));
                panic!(
                    "command timed out after {}s; see {}",
                    timeout.as_secs(),
                    log_path.display()
                );
            }
        }
    }
}

fn parse_task_events_from_stdout(stdout: &str) -> Vec<SessionEvent> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<SessionEvent>(line).ok())
        .collect()
}

fn assert_round_trip_events(events: &[SessionEvent]) {
    let pos = |pred: fn(&SessionEvent) -> bool, label: &str| {
        events.iter().position(pred).unwrap_or_else(|| panic!("expected {label} event"))
    };

    // The scenario has 5 plan steps: workspace check, unit tests, integration tests,
    // file edits, and summary report.
    // Plans come through as Log events from the ACP translation (sessionUpdate::plan).
    pos(
        |ev| {
            matches!(ev, SessionEvent::Log { message, .. } if message.contains("Plan:") && message.contains("entries"))
                || matches!(ev, SessionEvent::Thought { thought, .. } if thought.contains("Plan"))
        },
        "plan event (Log or Thought)",
    );

    // Tool 1: list-dir (directory listing)
    pos(
        |ev| matches!(ev, SessionEvent::ToolUse { tool_execution_id, .. } if tool_execution_id == "list-dir"),
        "tool use list-dir",
    );

    // Scenario has 4 file edits, including acp_round_trip.txt.
    // File operations come through as RawAcpMessage (fs/write_text_file) or FileEdit events.
    pos(
        |ev| {
            matches!(ev, SessionEvent::FileEdit { file_path, .. } if file_path.contains("acp_round_trip"))
                || matches!(ev, SessionEvent::RawAcpMessage { raw_json, method, .. }
                    if method.as_ref().map(|m| m.as_str()) == Some("fs/write_text_file")
                        && raw_json.contains("acp_round_trip"))
        },
        "file operation (FileEdit or RawAcpMessage)",
    );

    // Tool result from any of the 3 tools
    pos(
        |ev| {
            matches!(ev, SessionEvent::ToolResult { tool_execution_id, .. } if
                tool_execution_id == "list-dir" ||
                tool_execution_id == "run-unit-tests" ||
                tool_execution_id == "run-integration-tests"
            )
        },
        "tool result",
    );

    // Permission requests come through as RawAcpMessage (session/request_permission) or Log events.
    pos(
        |ev| {
            matches!(ev, SessionEvent::Log { message, .. } if message.contains("permission"))
                || matches!(ev, SessionEvent::RawAcpMessage { method, .. }
                    if method.as_ref().map(|m| m.as_str()) == Some("session/request_permission"))
        },
        "permission event (Log or RawAcpMessage)",
    );
}

/// Tests ACP round-trip produces expected JSON-normalized SessionEvents.
#[test]
fn acp_round_trip_json_normalized() {
    if cfg!(windows) {
        return;
    }

    #[allow(deprecated)]
    let ah_bin = assert_cmd::cargo::cargo_bin("ah");
    #[allow(deprecated)]
    let mock_agent_bin = assert_cmd::cargo::cargo_bin("mock-agent");
    let scenario = scenario_path("acp_round_trip");
    let test_run_dir = create_test_run_dir("acp_round_trip_json_normalized");
    let log_path = test_run_dir.join("acp_round_trip_json_normalized.log");

    let output = Command::new(&ah_bin)
        .arg("tui")
        .arg("acp-client")
        .arg("--acp-agent-cmd")
        .arg(format!(
            "{} --disable-follower --scenario {}",
            mock_agent_bin.display(),
            scenario.to_string_lossy()
        ))
        .arg("--prompt")
        .arg("ping the system")
        .current_dir(&test_run_dir)
        .env("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "15000")
        .output()
        .expect("failed to run acp client");
    write_output_log(&log_path, &output, None);

    assert!(
        output.status.success(),
        "acp client failed: {}\nstdout:\n{}\nstderr:\n{}\nlog: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        log_path.display()
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    let json_lines: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    assert!(
        !json_lines.is_empty(),
        "no json-normalized lines in stdout:\n{}",
        stdout
    );

    let events = parse_task_events_from_stdout(&stdout);
    assert_round_trip_events(&events);
}

/// Tests ACP round-trip recording captures terminal output and events.
///
/// # Known Issue
///
/// This test is currently failing because the mock-agent's llmResponse events
/// (containing "round trip start" and "round trip done") are not being captured
/// in the recording. The scenario timeline appears to terminate after the
/// agentPermissionRequest without sending the subsequent llmResponse events.
///
/// Possible causes being investigated:
/// 1. Scenario missing `- complete: true` at the end, causing early termination
/// 2. Session/connection closing after permission grant before llmResponse is sent
/// 3. Timing issue with how mock-agent processes the end of the timeline
///
/// The test assertion is correct - it expects llmResponse content to appear in
/// the terminal output. The AHR recording captures the PTY output of the
/// acp-client, which should include rendered messages from AgentMessageChunk events.
#[test]
#[ignore = "known issue: headless ACP recorder round-trip does not terminate reliably"]
fn acp_round_trip_recording() {
    // TODO: Fix mock-agent to ensure llmResponse events are sent before session ends.
    // The scenario's llmResponse section should generate AgentMessageChunk events
    // with content "round trip start" and "round trip done", but these are not
    // appearing in the captured output.
    skip_in_ci!("mock-agent llmResponse events not reaching client - needs investigation");

    if cfg!(windows) {
        return;
    }

    #[allow(deprecated)]
    let ah_bin = assert_cmd::cargo::cargo_bin("ah");
    #[allow(deprecated)]
    let mock_agent_bin = assert_cmd::cargo::cargo_bin("mock-agent");
    let scenario = scenario_path("acp_round_trip");

    let test_run_dir = create_test_run_dir("acp_round_trip_recording");
    let ahr_path = test_run_dir.join("acp_round_trip.ahr");
    let log_path = test_run_dir.join("acp_round_trip_recording.log");

    let mut cmd = Command::new(&ah_bin);
    cmd.current_dir(&test_run_dir)
        .arg("agent")
        .arg("record")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--headless")
        .arg("--session-id")
        .arg("acp-round-trip")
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
        .arg("ping the system")
        .env("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "60000");

    let output = run_command_with_timeout(&mut cmd, Duration::from_secs(90), &log_path);
    if !output.status.success() {
        panic!(
            "acp recording failed: {:?}\nstdout:\n{}\nstderr:\n{}\nlog: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            log_path.display()
        );
    }

    assert!(ahr_path.exists(), "recording not created at {:?}", ahr_path);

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
    let nowhitespace: String = joined.replace("\\n", "").split_whitespace().collect();
    for needle in ["round trip start", "round trip done"] {
        let compact: String = needle.replace("\\n", "").split_whitespace().collect();
        assert!(
            nowhitespace.contains(&compact),
            "recorded AHR missing terminal snippet {:?}; snapshot:\n{}",
            needle,
            joined
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let events = parse_task_events_from_stdout(&stdout);
    assert_round_trip_events(&events);
}
