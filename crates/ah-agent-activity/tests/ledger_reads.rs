// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session whose state comes from Claude Code's task ledger knows the
//! ledger's classes only once the ledger has read the agent's main transcript
//! (`specs/Session-Activity-States.md` § Where the state is computed and how
//! it travels; OD-19 (c)). Until then they are unobservable, never zero.
//!
//! The defect this pins (issue 2026-11-11, ledger-sourced sessions report no
//! background work their screens show): fleet sessions resumed with
//! `ah claude -- --resume <id>` kept writing a transcript the recorder never
//! forwarded, yet published every class as known and empty, so a session
//! with three Monitors running read as waiting on the operator with nothing
//! unobservable.
//!
//! No mocks: a real `ActivityTracker`, `ClaudeTaskLedger` and
//! `StatePublisher`, fed as the recorder feeds them.

use ah_agent_activity::{
    ActivityTracker, ClaudeTaskLedger, Observability, ParkKind, Signal, StatePublisher,
    StateSource, Ui, parse_rfc3339_ms,
};
use serde_json::{Value, json};

const T0: u64 = 1_794_427_200_000;
const ALL_CLASSES: [&str; 6] = [
    "tool_executions",
    "sub_agents",
    "watchers",
    "background",
    "schedules",
    "queued_input",
];

/// `at_ms`, a whole second within the minute after [`T0`], as a transcript
/// line's `timestamp`.
fn stamp(at_ms: u64) -> String {
    let seconds = (at_ms - T0) / 1_000;
    assert!(seconds < 60 && at_ms % 1_000 == 0, "a whole second of T0's minute");
    let text = format!("2026-11-11T20:00:{seconds:02}.000Z");
    assert_eq!(parse_rfc3339_ms(&text), Some(at_ms));
    text
}

/// A main-transcript Monitor launch: the agent's call and its result, as
/// Claude Code 2.1.312 writes them (measured on m4, 2026-11-11).
fn monitor_launch(at_ms: u64) -> [String; 2] {
    [
        json!({
            "type": "assistant", "isSidechain": false, "timestamp": stamp(at_ms),
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu_monitor_1", "name": "Monitor",
                "input": {"command": "tail -f build.log", "description": "build"},
            }]},
        })
        .to_string(),
        json!({
            "type": "user", "isSidechain": false, "timestamp": stamp(at_ms),
            "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu_monitor_1", "content": "started",
            }]},
            "toolUseResult": {"taskId": "bv45hgcl7", "timeoutMs": 1_800_000, "persistent": false},
        })
        .to_string(),
    ]
}

fn unobservable(payload: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = payload["unobservable"]
        .as_array()
        .expect("the payload names its unobservable classes")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    names.sort_unstable();
    names
}

fn sorted(names: &[&'static str]) -> Vec<&'static str> {
    let mut names = names.to_vec();
    names.sort_unstable();
    names
}

/// A ledger-fed recording starts with the ledger's classes unobservable; its
/// hooks alone (a turn and its `Stop`) leave them so, and so does a
/// sub-agent's transcript. The first line of the main transcript makes them
/// known, and the work it names is counted.
#[test]
fn the_ledger_classes_stay_unobservable_until_the_main_transcript_is_read() {
    let mut tracker = ActivityTracker::new(Observability::none());
    let mut ledger = ClaudeTaskLedger::default();
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);

    // The hooks: a turn starts and ends; no transcript line has been read.
    tracker.apply(Signal::Tick { now_ms: T0 });
    tracker.apply(Signal::TurnStarted);
    tracker.apply(Signal::ParkedAt {
        kind: ParkKind::TurnEnded,
        at_ms: T0 + 10_000,
    });
    tracker.apply(Signal::Screen(Ui::IdlePrompt));
    let unread = publisher
        .observe(&tracker, T0 + 10_000)
        .payload
        .expect("the first observation is published");
    assert_eq!(unread["state"], "waiting_on_operator");
    assert_eq!(
        unobservable(&unread),
        sorted(&ALL_CLASSES),
        "nothing read: no class is known, so none may be published as zero: {unread}"
    );

    // A sub-agent's transcript is not the agent's main transcript.
    let sidechain = json!({
        "type": "assistant", "isSidechain": true, "timestamp": stamp(T0 + 1_000),
        "message": {"role": "assistant", "content": [{"type": "text", "text": "working"}]},
    })
    .to_string();
    for signal in ledger.raw_line_signals(&sidechain, T0 + 11_000) {
        tracker.apply(signal);
    }
    assert_eq!(
        unobservable(
            &publisher
                .observe(&tracker, T0 + 11_000)
                .payload
                .unwrap_or(unread.clone())
        ),
        sorted(&ALL_CLASSES),
        "a sub-agent's line does not stand for the main transcript"
    );

    // The main transcript, read late: the Monitor the agent started before
    // its `Stop` holds the session in background work.
    for line in monitor_launch(T0 + 2_000) {
        for signal in ledger.raw_line_signals(&line, T0 + 12_000) {
            tracker.apply(signal);
        }
    }
    let read = publisher
        .observe(&tracker, T0 + 12_000)
        .payload
        .expect("reading the main transcript changes the state");
    assert_eq!(read["state"], "waiting_on_background", "{read}");
    assert_eq!(read["counts"]["watchers"], 1, "{read}");
    assert!(
        unobservable(&read).is_empty(),
        "the ledger has read the main transcript: every class it observes is known: {read}"
    );
}

/// A ledger that reads the main transcript makes its classes known even when
/// the line names no work, so an idle session read from its transcript
/// publishes zero counts, not unobservable ones.
#[test]
fn a_main_transcript_line_without_work_makes_the_classes_known_and_empty() {
    let mut tracker = ActivityTracker::new(Observability::none());
    let mut ledger = ClaudeTaskLedger::default();
    let prompt = json!({
        "type": "user", "isSidechain": false, "timestamp": stamp(T0),
        "message": {"role": "user", "content": "hello"},
    })
    .to_string();
    for signal in ledger.raw_line_signals(&prompt, T0) {
        tracker.apply(signal);
    }
    let payload = StatePublisher::new(StateSource::ClaudeTaskLedger)
        .observe(&tracker, T0)
        .payload
        .expect("published");
    assert!(unobservable(&payload).is_empty(), "{payload}");
    for class in ALL_CLASSES {
        assert_eq!(payload["counts"][class], 0, "{class}: {payload}");
    }
}
