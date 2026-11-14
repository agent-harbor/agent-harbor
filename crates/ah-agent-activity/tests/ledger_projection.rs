// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ledger projection a recorder records in the AHR for every transcript
//! line it applies, and the rebuild of the ledger from it by a runner that
//! continues the recording (`specs/Session-Activity-States.md` T10, § The
//! ledger projection; operator decision 2, 2026-11-13).
//!
//! The scenarios' lines are checked in `session_state_scenarios.rs`; these
//! are the shapes the scenarios do not write (interrupts inside a tool
//! result, local commands, a compaction's summary, `remove`s naming one of
//! two queued items, a sub-agent's queued command, a stopped wakeup loop,
//! a revived sub-agent, a line without a timestamp), and what a projection
//! must not carry.
//!
//! No mocks: the real `ClaudeTaskLedger` reads the lines and their
//! projections.

use ah_agent_activity::{ClaudeTaskLedger, Signal, ledger_projection, reduce_queued_text};
use serde_json::{Value, json};

const AT: &str = "2026-11-13T10:00:00.000Z";
const NOW_MS: u64 = 1_794_567_600_000;

fn notification(task: &str, status: Option<&str>, result: &str) -> String {
    let status = status.map(|s| format!("<status>{s}</status>")).unwrap_or_default();
    format!(
        "<task-notification>\n<task-id>{task}</task-id>\n{status}\n<summary>done</summary>\n\
         <result>{result}</result>\n</task-notification>"
    )
}

/// Lines of one session, in order, each of a shape the ledger reads.
fn session() -> Vec<Value> {
    vec![
        json!({"type": "user", "timestamp": AT, "origin": {"kind": "human", "extra": 1},
               "message": {"role": "user", "content": "please refactor the parser (private words)"}}),
        json!({"type": "user", "timestamp": AT, "isMeta": true,
               "message": {"content": "<command-name>/model</command-name>"}}),
        json!({"type": "user", "timestamp": AT, "isMeta": true,
               "message": {"content": [{"type": "text", "text": "Stop hook feedback: keep going"}]}}),
        json!({"type": "user", "timestamp": AT, "isCompactSummary": true,
               "message": {"content": "This session is being continued"}}),
        json!({"type": "assistant", "timestamp": AT, "message": {"model": "claude-opus", "content": [
            {"type": "text", "text": "I will start three things"},
            {"type": "tool_use", "id": "t-agent", "name": "Agent", "input": {"prompt": "secret plan", "description": "d"}},
            {"type": "tool_use", "id": "t-bash", "name": "Bash", "input": {"command": "cargo build", "run_in_background": true}},
            {"type": "tool_use", "id": "t-mon", "name": "Monitor", "input": {"command": "tail -f log"}},
            {"type": "tool_use", "id": "t-wake", "name": "ScheduleWakeup", "input": {"delaySeconds": 60}},
        ]}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-agent", "content": "launched: secret output"}]},
               "toolUseResult": {"status": "async_launched", "agentId": "a1", "prompt": "secret plan",
                                 "outputFile": "/tmp/out"}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-bash", "content": "Command running"}]},
               "toolUseResult": {"backgroundTaskId": "b1", "stdout": "secret stdout", "interrupted": false}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-mon", "content": "watching"}]},
               "toolUseResult": {"taskId": "m1", "timeoutMs": 60_000, "persistent": false}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-wake", "content": "scheduled"}]},
               "toolUseResult": {"scheduledFor": NOW_MS + 60_000}}),
        // A sub-agent's own background command, and its notification as a
        // queued command in the sub-agent's transcript.
        json!({"type": "assistant", "timestamp": AT, "isSidechain": true, "message": {"content": [
            {"type": "tool_use", "id": "t-sub", "name": "Bash", "input": {"command": "sleep 5"}}]}}),
        json!({"type": "user", "timestamp": AT, "isSidechain": true, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-sub", "content": "ok"}]},
               "toolUseResult": {"backgroundTaskId": "b2"}}),
        json!({"type": "attachment", "timestamp": AT, "isSidechain": true, "attachment": {
            "type": "queued_command", "prompt": notification("b2", Some("completed"), "secret")}}),
        // Two queued items whose notification blocks are the same; the
        // `remove` names the first.
        json!({"type": "queue-operation", "timestamp": AT, "operation": "enqueue",
               "content": notification("b1", Some("completed"), "first")}),
        json!({"type": "queue-operation", "timestamp": AT, "operation": "enqueue",
               "content": notification("b1", Some("completed"), "second")}),
        json!({"type": "queue-operation", "timestamp": AT, "operation": "remove",
               "content": notification("b1", Some("completed"), "first")}),
        json!({"type": "queue-operation", "timestamp": AT, "operation": "dequeue"}),
        // A Monitor event (no status) ends nothing.
        json!({"type": "queue-operation", "timestamp": AT, "operation": "enqueue",
               "content": notification("m1", None, "a line")}),
        json!({"type": "system", "timestamp": AT, "subtype": "scheduled_task_fire"}),
        json!({"type": "assistant", "timestamp": AT, "message": {"content": [
            {"type": "tool_use", "id": "t-send", "name": "SendMessage", "input": {"to": "a1", "message": "again"}},
            {"type": "tool_use", "id": "t-stop", "name": "TaskStop", "input": {"task_id": "m1"}},
            {"type": "tool_use", "id": "t-kill", "name": "KillShell", "input": {"shell_id": "b9"}},
            {"type": "tool_use", "id": "t-wake2", "name": "ScheduleWakeup", "input": {}},
        ]}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-send", "content": "sent"}]},
               "toolUseResult": {"revivedAgentId": "a1"}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-stop", "content": "stopped"},
                  {"type": "tool_result", "tool_use_id": "t-kill", "content": "killed"}]}}),
        json!({"type": "user", "timestamp": AT, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": "t-wake2", "content": "stopped"}]},
               "toolUseResult": {"stopped": true, "cancelledWakeups": 1}}),
        // An interrupt inside a pending call's result, then one as a prompt.
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t-long", "name": "Bash", "input": {"command": "sleep 99"}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t-long",
            "content": [{"type": "text", "text": "[Request interrupted by user for tool use]"}]}]}}),
        json!({"type": "user", "timestamp": AT,
               "message": {"content": "[Request interrupted by user]"}}),
        // A tool result whose id is not a string is no result, and the line
        // is a prompt (a meta one, which starts nothing).
        json!({"type": "user", "timestamp": AT, "isMeta": true, "message": {"content": [
                  {"type": "tool_result", "tool_use_id": null, "content": "odd"}]}}),
        // An API error ends the turn.
        json!({"type": "assistant", "timestamp": AT, "isApiErrorMessage": true,
               "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "rate limited"}]}}),
    ]
}

/// `signals` as they can be compared between a line and its projection: a
/// queued item's text reduced, and a task's command left out (the projection
/// keeps no command; a task read from it is described by its tool's name).
/// Neither changes what is counted.
fn comparable(signals: Vec<Signal>) -> Vec<Signal> {
    signals
        .into_iter()
        .map(|signal| match signal {
            Signal::QueuedInput { text } => Signal::QueuedInput {
                text: reduce_queued_text(&text),
            },
            Signal::QueuedInputTaken { text } => Signal::QueuedInputTaken {
                text: reduce_queued_text(&text),
            },
            Signal::BackgroundTaskStarted { id, now_ms, .. } => Signal::BackgroundTaskStarted {
                id,
                command: String::new(),
                now_ms,
            },
            Signal::WatcherStarted { id, kind, .. } => Signal::WatcherStarted {
                id,
                kind,
                command: String::new(),
            },
            other => other,
        })
        .collect()
}

fn sidechain(line: &Value) -> bool {
    line.get("isSidechain").and_then(Value::as_bool).unwrap_or(false)
}

#[test]
fn test_ni_d2_a_projection_gives_the_ledger_the_lines_signals() {
    let mut from_lines = ClaudeTaskLedger::default();
    let mut from_projections = ClaudeTaskLedger::default();
    for (index, line) in session().iter().enumerate() {
        let expected = comparable(from_lines.signals(line, sidechain(line), NOW_MS));
        // The projection says itself whether it is a sub-agent's line, as a
        // replay reads it.
        let actual = comparable(
            ledger_projection(line)
                .map(|projected| {
                    from_projections.signals(&projected, sidechain(&projected), NOW_MS)
                })
                .unwrap_or_default(),
        );
        assert_eq!(actual, expected, "line {index}: {line}");
        assert!(
            !expected.is_empty() || ledger_projection(line).is_some(),
            "the fixture's line {index} should give the ledger something"
        );
    }
}

/// A queued item is reduced to its notification blocks' ids and statuses: a
/// notification's result and a prompt typed while the agent works are not
/// kept, and two items that differ only there reduce alike, which leaves a
/// `remove` of either the same count.
#[test]
fn test_ni_d2_a_queued_item_keeps_only_its_notifications_ids_and_statuses() {
    let first = notification("b1", Some("completed"), "first");
    let second = notification("b1", Some("completed"), "second");
    assert_eq!(
        reduce_queued_text(&first),
        "<task-notification><task-id>b1</task-id><status>completed</status></task-notification>"
    );
    assert_eq!(reduce_queued_text(&first), reduce_queued_text(&second));
    assert_eq!(reduce_queued_text("please also run the linter"), "");
    assert_eq!(
        reduce_queued_text(&notification("m1", None, "event")),
        "<task-notification><task-id>m1</task-id></task-notification>"
    );
}

#[test]
fn test_ni_d2_a_projection_carries_no_prompt_text_or_tool_output() {
    for line in session() {
        let Some(projected) = ledger_projection(&line) else {
            continue;
        };
        let text = projected.to_string();
        for private in [
            "private words",
            "secret",
            "I will start",
            "rate limited",
            "keep going",
            "cargo build",
            "tail -f",
            "sleep",
            "/model",
            "first",
            "a line",
        ] {
            assert!(!text.contains(private), "{private:?} in {text}");
        }
    }
}

#[test]
fn test_ni_d2_lines_the_ledger_reads_nothing_from_are_not_projected() {
    for line in [
        json!({"type": "summary", "summary": "x"}),
        json!({"type": "file-history-snapshot"}),
        json!({"type": "system", "subtype": "compact_boundary"}),
        json!({"type": "attachment", "attachment": {"type": "hook_success"}}),
        json!({"no": "type"}),
    ] {
        assert_eq!(ledger_projection(&line), None, "{line}");
    }
}

/// A runner that continues a recording rebuilds the ledger from the
/// projections its predecessor recorded (T10): a result read after the
/// restart is read as its call's. Without the rebuild a Monitor's result
/// whose call was read before the restart starts no watcher (the result
/// alone names no tool), and a wakeup fire takes no pending wakeup.
#[test]
fn test_ni_d2_a_rebuilt_ledger_reads_a_later_result_as_its_calls() {
    let before = [
        json!({"type": "assistant", "timestamp": AT, "message": {"content": [
            {"type": "tool_use", "id": "t-mon", "name": "Monitor", "input": {"command": "tail -f log"}}]}}),
    ];
    let after = json!({"type": "user", "timestamp": AT, "message": {"content": [
        {"type": "tool_result", "tool_use_id": "t-mon", "content": "watching"}]},
        "toolUseResult": {"taskId": "m1", "timeoutMs": 60_000, "persistent": false}});

    let mut rebuilt = ClaudeTaskLedger::default();
    for line in &before {
        rebuilt.replay_projection(&ledger_projection(line).expect("projected"), NOW_MS);
    }
    let signals = rebuilt.signals(&after, false, NOW_MS);
    assert!(
        signals
            .iter()
            .any(|s| matches!(s, Signal::WatcherStarted { id, .. } if id == "m1")),
        "the rebuilt ledger reads the result as the Monitor's: {signals:?}"
    );

    let fresh = ClaudeTaskLedger::default().signals(&after, false, NOW_MS);
    assert!(
        !fresh.iter().any(|s| matches!(s, Signal::WatcherStarted { .. })),
        "a ledger that was not rebuilt cannot: {fresh:?}"
    );
}

/// The agent whose lines a rebuild replayed has exited (T6): a wakeup it
/// scheduled will not fire, so the wakeup the next process schedules is the
/// one its fire takes. Without forgetting the old one, the fire took the dead
/// process's wakeup and left the live one pending.
#[test]
fn test_ni_d2_a_rebuilt_ledger_forgets_the_exited_processs_wakeups() {
    let wakeup = |id: &str, at: u64| {
        [
            json!({"type": "assistant", "timestamp": AT, "message": {"content": [
                {"type": "tool_use", "id": id, "name": "ScheduleWakeup", "input": {}}]}}),
            json!({"type": "user", "timestamp": AT, "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": "scheduled"}]},
                "toolUseResult": {"scheduledFor": at}}),
        ]
    };
    let mut ledger = ClaudeTaskLedger::default();
    for line in wakeup("t-old", NOW_MS + 3_600_000) {
        ledger.replay_projection(&ledger_projection(&line).expect("projected"), NOW_MS);
    }
    ledger.process_ended();

    let mut added = None;
    for line in wakeup("t-new", NOW_MS + 300_000) {
        for signal in ledger.signals(&line, false, NOW_MS) {
            if let Signal::ScheduleAdded { id, .. } = signal {
                added = Some(id);
            }
        }
    }
    let added = added.expect("the new process's wakeup is added");
    let fire = json!({"type": "system", "timestamp": AT, "subtype": "scheduled_task_fire"});
    let ended: Vec<Signal> = ledger
        .signals(&fire, false, NOW_MS)
        .into_iter()
        .filter(|signal| matches!(signal, Signal::TaskEnded { .. }))
        .collect();
    assert_eq!(ended, vec![Signal::TaskEnded { id: added }]);
}
