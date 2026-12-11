// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session whose state comes from Claude Code's task ledger knows the
//! ledger's classes only once the recorder's watcher follows the agent's main
//! transcript and has read it to its end, when the recorder sends
//! [`Signal::ClassesObserved`] (`specs/Session-Activity-States.md` T0;
//! OD-19 (c)). Until then they are unobservable, never zero.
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
    assert!(
        seconds < 60 && at_ms.is_multiple_of(1_000),
        "a whole second of T0's minute"
    );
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
/// sub-agent's transcript. Work the ledger reads is counted in its class, and
/// the recorder's `ClassesObserved` (its watcher follows the main transcript)
/// makes the rest known, keeping what was counted.
#[test]
fn the_ledger_classes_stay_unobservable_until_the_main_transcript_is_followed() {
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
        unobservable(&publisher.observe(&tracker, T0 + 11_000).payload.unwrap_or(unread.clone())),
        sorted(&ALL_CLASSES),
        "a sub-agent's line does not stand for the main transcript"
    );

    // The main transcript, read late: the Monitor the agent started before
    // its `Stop` holds the session in background work. Then the watcher has
    // read the transcript to its end.
    for line in monitor_launch(T0 + 2_000) {
        for signal in ledger.raw_line_signals(&line, T0 + 12_000) {
            tracker.apply(signal);
        }
    }
    tracker.apply(Signal::ClassesObserved(ClaudeTaskLedger::observability()));
    let read = publisher
        .observe(&tracker, T0 + 12_000)
        .payload
        .expect("reading the main transcript changes the state");
    assert_eq!(read["state"], "waiting_on_background", "{read}");
    assert_eq!(read["counts"]["watchers"], 1, "{read}");
    assert!(
        unobservable(&read).is_empty(),
        "the watcher follows the main transcript: every class the ledger observes is known: {read}"
    );
}

/// Before the watcher follows the main transcript, the ledger's lines alone
/// make known only the class of the work they name: the others stay
/// unobservable, not zero.
#[test]
fn work_read_before_the_transcript_is_followed_makes_known_only_its_class() {
    let mut tracker = ActivityTracker::new(Observability::none());
    let mut ledger = ClaudeTaskLedger::default();
    for line in monitor_launch(T0) {
        for signal in ledger.raw_line_signals(&line, T0) {
            tracker.apply(signal);
        }
    }
    let payload = StatePublisher::new(StateSource::ClaudeTaskLedger)
        .observe(&tracker, T0)
        .payload
        .expect("published");
    assert_eq!(payload["counts"]["watchers"], 1, "{payload}");
    let unobservable = unobservable(&payload);
    for class in ["sub_agents", "background", "schedules", "queued_input"] {
        assert!(unobservable.contains(&class), "{class}: {payload}");
    }
}

/// A followed transcript the agent writes nothing to (an idle resumed
/// Claude Code: its earlier process's background work died with it) is
/// observable with zero counts, so the resumed agent can be confirmed.
#[test]
fn a_followed_transcript_with_nothing_written_is_known_and_empty() {
    let mut tracker = ActivityTracker::new(Observability::none());
    tracker.apply(Signal::ClassesObserved(ClaudeTaskLedger::observability()));
    let payload = StatePublisher::new(StateSource::ClaudeTaskLedger)
        .observe(&tracker, T0)
        .payload
        .expect("published");
    assert!(unobservable(&payload).is_empty(), "{payload}");
    for class in ALL_CLASSES {
        assert_eq!(payload["counts"][class], 0, "{class}: {payload}");
    }
}

/// A watcher that stops following the main transcript after following it (it
/// failed closed) withdraws the ledger's classes: each one returns to
/// unobservable instead of keeping the ledger's last counts, and nothing
/// makes it known again, neither a ledger line still on its way nor a later
/// `ClassesObserved` (`specs/Session-Activity-States.md` T0; issue
/// 2026-11-11, ledger-sourced sessions report no background work their
/// screens show).
#[test]
fn a_withdrawn_ledger_is_unobservable_for_the_rest_of_the_session() {
    let mut tracker = ActivityTracker::new(Observability::none());
    let mut ledger = ClaudeTaskLedger::default();
    tracker.apply(Signal::ClassesObserved(ClaudeTaskLedger::observability()));
    for line in monitor_launch(T0) {
        for signal in ledger.raw_line_signals(&line, T0) {
            tracker.apply(signal);
        }
    }
    tracker.apply(Signal::SubAgentStarted {
        id: "agent-1".into(),
    });
    let mut publisher = StatePublisher::new(StateSource::ClaudeTaskLedger);
    let payload = publisher.observe(&tracker, T0).payload.expect("published");
    assert_eq!(payload["counts"]["watchers"], 1, "{payload}");
    assert_eq!(payload["counts"]["sub_agents"], 1, "{payload}");

    tracker.apply(Signal::ClassesWithdrawn(ClaudeTaskLedger::observability()));
    let payload = publisher.observe(&tracker, T0 + 1_000).payload.expect("published");
    assert_eq!(unobservable(&payload), sorted(&ALL_CLASSES), "{payload}");
    assert_eq!(
        tracker.next_deadline(),
        None,
        "no deadline outlives the items it would end"
    );

    // Nothing raises a withdrawn class again.
    for signal in [
        Signal::SubAgentFinished {
            id: "agent-1".into(),
        },
        Signal::SubAgentStarted {
            id: "agent-2".into(),
        },
        Signal::ToolStarted {
            id: "toolu_2".into(),
            command: "ls".into(),
        },
        Signal::WatcherEnded {
            id: "bv45hgcl7".into(),
        },
        Signal::QueuedInput {
            text: "next".into(),
        },
        Signal::ClassesObserved(ClaudeTaskLedger::observability()),
    ] {
        tracker.apply(signal);
    }
    tracker.apply(Signal::Tick { now_ms: T0 + 2_000 });
    let payload = publisher.observe(&tracker, T0 + 2_000).payload;
    let record = tracker.record();
    for (class, observed) in [
        ("tool_executions", &record.tool_executions),
        ("sub_agents", &record.sub_agents),
        ("watchers", &record.watchers),
        ("background", &record.background),
        ("schedules", &record.schedules),
        ("queued_input", &record.queued_input),
    ] {
        assert_eq!(
            *observed,
            ah_agent_activity::Observed::Unobservable,
            "{class}: {payload:?}"
        );
    }
}

/// Once the agent has exited, none of its tasks survives it (T6): a withdrawn
/// ledger's classes are known and empty again, and a withdrawal that arrives
/// after the exit (a watcher failing closed while it drains the session's
/// end) leaves them so.
#[test]
fn a_withdrawn_ledger_is_known_and_empty_once_the_agent_exits() {
    for withdraw_first in [true, false] {
        let mut tracker = ActivityTracker::new(Observability::none());
        tracker.apply(Signal::ClassesObserved(ClaudeTaskLedger::observability()));
        tracker.apply(Signal::SubAgentStarted {
            id: "agent-1".into(),
        });
        let signals = [
            Signal::ClassesWithdrawn(ClaudeTaskLedger::observability()),
            Signal::AgentExited,
        ];
        let order: Vec<Signal> = if withdraw_first {
            signals.into_iter().collect()
        } else {
            signals.into_iter().rev().collect()
        };
        for signal in order {
            tracker.apply(signal);
        }
        let payload = StatePublisher::new(StateSource::ClaudeTaskLedger)
            .observe(&tracker, T0)
            .payload
            .expect("published");
        assert!(
            unobservable(&payload).is_empty(),
            "withdraw_first={withdraw_first}: {payload}"
        );
        for class in ALL_CLASSES {
            assert_eq!(
                payload["counts"][class], 0,
                "withdraw_first={withdraw_first} {class}: {payload}"
            );
        }
    }
}

/// The ledger dates each signal by its line's own `timestamp`, as Claude Code
/// writes it (`2026-11-05T10:00:00.123Z`; fraction optional, `Z` or
/// `+00:00`), so a transcript read again after a restart yields the same
/// deadlines. The fraction counts to the millisecond, the civil date is read
/// across month, year, century and leap-day boundaries, and any other offset
/// or shape is refused rather than misread, as is an instant before 1970.
#[test]
fn transcript_timestamps_are_read_to_the_millisecond_or_refused() {
    for (text, epoch_ms) in [
        ("1970-01-01T00:00:00Z", 0),
        ("2026-11-11T20:00:00Z", T0),
        ("2026-11-11T20:00:00.123Z", T0 + 123),
        ("2026-11-11T20:00:00.123+00:00", T0 + 123),
        ("2026-11-11T20:00:00.5Z", T0 + 500),
        ("2026-11-11T20:00:00.123456Z", T0 + 123),
        ("2026-01-31T12:34:56.007Z", 1_769_862_896_007),
        ("2024-02-29T23:59:59.999Z", 1_709_251_199_999),
        ("2000-01-01T00:00:00Z", 946_684_800_000),
        ("2000-03-01T00:00:00Z", 951_868_800_000),
        ("1999-12-31T23:59:59.5Z", 946_684_799_500),
        ("2100-12-31T23:59:59Z", 4_133_980_799_000),
        // A leap second is the next day's first instant.
        ("2016-12-31T23:59:60Z", 1_483_228_800_000),
    ] {
        assert_eq!(parse_rfc3339_ms(text), Some(epoch_ms), "{text}");
    }
    for text in [
        "",
        "2026-11-11",
        "2026-11-11 20:00:00Z",
        "2026-11-11T20:00:00",
        "2026-11-11T20:00:00+01:00",
        "2026-11-11T20:00Z",
        "2026-00-11T20:00:00Z",
        "2026-13-11T20:00:00Z",
        "2026-11-00T20:00:00Z",
        "2026-11-32T20:00:00Z",
        "2026-11-11T24:00:00Z",
        "2026-11-11T20:60:00Z",
        "2026-11-11T20:00:61Z",
        "2026-11-11T20:00:00.1a3Z",
        "1969-12-31T23:59:59Z",
    ] {
        assert_eq!(parse_rfc3339_ms(text), None, "{text:?} is refused");
    }
}
