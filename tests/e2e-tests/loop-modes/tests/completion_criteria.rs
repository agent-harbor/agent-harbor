// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task completion criteria end to end (`specs/Task-Completion-Criteria.md`).
//!
//! A REST task (`POST /api/v1/tasks`) declares that `report.md` must exist and
//! say `DONE`, checked by a validator command. The REAL `ah` binary, its
//! private daemon and REST executor, and the REAL Claude Code run it; the
//! agent writes the report with its own shell tool, as the scripted provider
//! tells it to.
//!
//! - `test_tcc_a_rest_task_whose_agent_writes_its_report_completes`: the
//!   agent writes the finished report and exits; the check is met and the
//!   session is `completed`.
//! - `test_tcc_a_rest_task_that_fails_its_check_is_continued_and_completes`:
//!   the agent writes a draft; the check is not met, Agent Harbor continues
//!   the session with a follow-up turn quoting the validator's report, the
//!   agent finishes the report in that turn, and the session is `completed`.
//!
//! # Mocks
//!
//! Only the LLM provider: `llm-api-proxy test-server` loaded with
//! `scenarios/completion-criteria.yaml`, because a real model is neither
//! deterministic nor free. The agent CLI, `ah`, the daemon, the executor, the
//! recorder, the validator and the continuation are real.

use std::fs;
use std::time::{Duration, Instant};

use loop_modes_e2e::{LoopModeTest, Seam};
use serde_json::{Value, json};

const AGENT: &str = "claude";
const SCENARIO: &str = "completion-criteria.yaml";

/// Skip, recorded rather than printed, when `ah`, the agent CLI or the mock
/// provider is absent (`loop_modes.rs` gives the reason).
macro_rules! require_agent {
    () => {
        if let Some(unavailable) = loop_modes_e2e::unavailable_for(AGENT, Seam::SessionEdit) {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return;
        }
    };
}

/// Create a task whose prompt carries `marker`, with the criteria, and answer
/// its session id.
fn create_task(t: &LoopModeTest, marker: &str) -> String {
    // A `git_worktree` session (the one a follow-up turn can resume: the
    // resume forks the session's own worktree) needs a commit to branch from.
    t.commit_workspace_baseline().expect("commit the workspace baseline");
    t.ensure_daemon();
    let body = json!({
        "prompt": format!("{marker} Write report.md; it is finished when it says DONE."),
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": t.workspace().display().to_string(),
        "working_copy_mode": "git_worktree",
        "agents": [{ "agent": { "software": AGENT, "version": "latest" }, "model": "default" }],
        "output": { "format": "text", "flavor": "native", "nonInteractive": true },
        "completionCriteria": {
            "requiredPaths": ["report.md"],
            "validator": {
                "argv": ["sh", "-c", "grep -q DONE report.md || { echo 'report.md: not finished, it must say DONE'; exit 3; }"],
                "timeoutSecs": 60
            },
            "maxAttempts": 3
        },
    });
    let (status, response) = t.rest_post("/tasks", body.clone()).expect("POST /tasks");
    assert!(status < 300, "the task was refused: {status} {response}");
    response["session_ids"][0]
        .as_str()
        .or_else(|| response["sessionIds"][0].as_str())
        .unwrap_or_else(|| panic!("no session id in {response}"))
        .to_string()
}

/// How long a session may stay `interrupted` before the test reads it as
/// settled there: a check that is not met leaves it `interrupted` briefly,
/// until its follow-up turn resumes it.
const INTERRUPTED_SETTLES_AFTER: Duration = Duration::from_secs(90);

/// Wait until the session settles, answering its status and its events.
fn settled(t: &LoopModeTest, session_id: &str) -> (String, Value) {
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut interrupted_since: Option<Instant> = None;
    loop {
        let (_, body) = t.rest_get(&format!("/sessions/{session_id}")).expect("read the session");
        let state = body["status"].as_str().unwrap_or_default().to_string();
        interrupted_since = match (state.as_str(), interrupted_since) {
            ("interrupted", Some(since)) => Some(since),
            ("interrupted", None) => Some(Instant::now()),
            _ => None,
        };
        let interrupted_for_good =
            interrupted_since.is_some_and(|since| since.elapsed() > INTERRUPTED_SETTLES_AFTER);
        if matches!(
            state.as_str(),
            "completed" | "failed" | "cancelled" | "stopped"
        ) || interrupted_for_good
        {
            let (_, events) = t
                .rest_get(&format!("/sessions/{session_id}/events/history"))
                .unwrap_or((0, Value::Null));
            if state != "completed" {
                // Why it did not complete, for the failure that follows.
                let (_, logs) =
                    t.rest_get(&format!("/sessions/{session_id}/logs")).unwrap_or((0, Value::Null));
                let daemon = fs::read_to_string(t.daemon_log_file()).unwrap_or_default();
                let tail: String =
                    daemon.chars().rev().take(6000).collect::<Vec<_>>().into_iter().rev().collect();
                let failure = format!("logs: {logs}\n--- daemon log tail ---\n{tail}");
                return (state, json!({ "events": events, "diagnostics": failure }));
            }
            return (state, events);
        }
        assert!(
            Instant::now() < deadline,
            "session {session_id} never settled (last status {state:?}); daemon log: {}",
            t.daemon_log_file().display()
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// The `session.completion_check` records among `events`, as their payloads:
/// every object, at any depth, named so and carrying a JSON payload (the
/// events route's envelope is not this test's concern).
fn checks(events: &Value) -> Vec<Value> {
    fn walk(value: &Value, found: &mut Vec<Value>) {
        match value {
            Value::Object(map) => {
                if map.get("name").and_then(Value::as_str) == Some("session.completion_check") {
                    if let Some(record) = map
                        .get("payload")
                        .and_then(Value::as_str)
                        .and_then(|payload| serde_json::from_str(payload).ok())
                    {
                        found.push(record);
                        return;
                    }
                }
                map.values().for_each(|inner| walk(inner, found));
            }
            Value::Array(items) => items.iter().for_each(|inner| walk(inner, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(events, &mut found);
    // In the order they were made, whatever order the route lists them in.
    found.sort_by_key(|record| record["turn"].as_u64().unwrap_or_default());
    found
}

/// TCC-AREQ3, TCC-AREQ6: the agent writes the finished report; its exit is
/// evaluated, met, and the task's session is `completed`.
///
/// @tag completion-criteria
/// @tag e2e
/// @spec specs/Task-Completion-Criteria.md
#[test]
fn test_tcc_a_rest_task_whose_agent_writes_its_report_completes() {
    require_agent!();
    let t = LoopModeTest::new(AGENT, SCENARIO).expect("prepare the harness");
    let session = create_task(&t, "TCC-PASS[a]");
    let (status, events) = settled(&t, &session);
    assert_eq!(status, "completed", "events: {events}");
    let report = fs::read_to_string(t.workspace().join("report.md")).unwrap_or_default();
    let records = checks(&events);
    assert!(
        records.iter().any(|record| record["verdict"] == "met"),
        "a met check is on record: {records:?}; report: {report:?}"
    );
    t.assert_llm_traffic_was_mocked();
}

/// TCC-AREQ7: the draft fails the check; Agent Harbor continues the session
/// with a follow-up turn quoting the validator, the agent finishes the
/// report in it, and the session is `completed`.
///
/// @tag completion-criteria
/// @tag e2e
/// @spec specs/Task-Completion-Criteria.md
#[test]
fn test_tcc_a_rest_task_that_fails_its_check_is_continued_and_completes() {
    require_agent!();
    let t = LoopModeTest::new(AGENT, SCENARIO).expect("prepare the harness");
    let session = create_task(&t, "TCC-FIX[b]");
    let (status, events) = settled(&t, &session);
    let records = checks(&events);
    assert_eq!(status, "completed", "checks: {records:?}; events: {events}");
    let verdicts: Vec<&str> =
        records.iter().filter_map(|record| record["verdict"].as_str()).collect();
    assert_eq!(verdicts, vec!["not_met", "met"], "events: {events}");
    let follow_up = t
        .upstream_requests()
        .iter()
        .flat_map(|request| request.user_texts())
        .find(|text| text.contains("completion criteria are not met yet"))
        .unwrap_or_else(|| panic!("the follow-up turn never reached the agent; events: {events}"));
    assert!(
        follow_up.contains("report.md: not finished, it must say DONE"),
        "the follow-up quotes the validator: {follow_up}"
    );
    t.assert_llm_traffic_was_mocked();
}
