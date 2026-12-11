// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics summaries at their edges (`specs/Session-Analytics.md`
//! § "Session activity model", § "Aggregation Tiers"; the doc comments of
//! `ah_analytics::activity`, `rollup` and `cpu_io`):
//!
//! - the activity model sorts its input by timestamp; a turn may last zero
//!   seconds, but never runs backwards; and a stream that has not ended (a
//!   live or truncated recording) closes its open turn at the pending request
//!   for input, or else at its last transition;
//! - an average or ratio over nothing is unknown (`None`), never `NaN` or
//!   infinite: the turn time of sessions without turns, the CPU-to-I/O-wait
//!   ratio of a window without I/O wait.
//!
//! Synthetic inputs only, no clocks. Each test writes its full output to its
//! own log (`ah_otel::test_support::TestLog`), whose path is printed only when
//! the test fails.

use ah_analytics::activity::Interval;
use ah_analytics::cpu_io::{IoBasis, ratio_between};
use ah_analytics::rollup::average_activity;
use ah_analytics::{SessionActivity, reconstruct};
use ah_hang_diag::progress::ProgressSample;
use ah_otel::test_support::TestLog;
use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome, SessionEvent};

/// Recorded out of order and never ended: start@0 → await@10 → human
/// resume@30 → await@45. Sorted, it is a turn, an idle wait and a second turn
/// that is still open, closed at the pending request for input (45). A stream
/// still working at its last transition closes its turn there.
#[test]
fn activity_of_an_unsorted_live_stream() {
    let mut log = TestLog::new("analytics-activity-live-stream");
    let events = [
        SessionEvent::session_awaiting_input("fr-2", 45),
        SessionEvent::session_resumed(SessionDeliverer::Human, 30),
        SessionEvent::session_started(0),
        SessionEvent::session_awaiting_input("fr-1", 10),
    ];
    let activity = reconstruct(&events);
    log.record("activity", &activity);
    assert_eq!(activity.idle, vec![Interval { start: 10, end: 30 }]);
    assert_eq!(
        activity.turns,
        vec![
            Interval { start: 0, end: 10 },
            Interval { start: 30, end: 45 }
        ],
        "the open turn closes at the pending request for input"
    );
    assert_eq!(activity.non_idle, activity.turns);

    let working = reconstruct(&[
        SessionEvent::session_resumed(SessionDeliverer::Human, 25),
        SessionEvent::session_started(5),
    ]);
    log.record("working", &working);
    assert_eq!(
        working.turns,
        vec![Interval { start: 5, end: 25 }],
        "a turn still working closes at the last transition"
    );
}

/// A session that requests input the instant it starts still had a turn, of
/// zero seconds; a request for input recorded before the session started
/// opens no turn running backwards, though the wait it began is idle.
#[test]
fn activity_turns_last_zero_seconds_but_never_run_backwards() {
    let mut log = TestLog::new("analytics-activity-turn-bounds");
    let instant = reconstruct(&[
        SessionEvent::session_started(10),
        SessionEvent::session_awaiting_input("fr-1", 10),
        SessionEvent::session_resumed(SessionDeliverer::Human, 20),
        SessionEvent::session_ended(SessionEndOutcome::Completed, 30),
    ]);
    log.record("instant", &instant);
    assert_eq!(
        instant.turns,
        vec![
            Interval { start: 10, end: 10 },
            Interval { start: 20, end: 30 }
        ]
    );
    assert_eq!(instant.turn_count(), 2);

    let backwards = reconstruct(&[
        SessionEvent::session_awaiting_input("fr-1", 5),
        SessionEvent::session_started(10),
        SessionEvent::session_resumed(SessionDeliverer::Human, 20),
        SessionEvent::session_ended(SessionEndOutcome::Completed, 30),
    ]);
    log.record("backwards", &backwards);
    assert_eq!(backwards.turns, vec![Interval { start: 20, end: 30 }]);
    assert_eq!(backwards.idle, vec![Interval { start: 5, end: 20 }]);
}

/// Sessions without a single turn have an average session time (zero) but no
/// average turn time.
#[test]
fn average_turn_time_of_sessions_without_turns_is_unknown() {
    let mut log = TestLog::new("analytics-average-without-turns");
    let quiet = SessionActivity::default();
    let averages = average_activity([&quiet, &quiet]);
    log.record("averages", &averages);
    assert_eq!(averages.session_count, 2);
    assert_eq!(averages.avg_turn_secs, None);
    assert_eq!(averages.avg_non_idle_secs, Some(0.0));
    assert_eq!(averages.avg_idle_secs, Some(0.0));
}

/// With delay accounting but no I/O wait in the window, the CPU-to-I/O-wait
/// ratio is undefined (`None`), not infinite.
#[test]
fn cpu_io_wait_ratio_without_wait_is_undefined() {
    let mut log = TestLog::new("analytics-cpu-io-without-wait");
    let previous = ProgressSample::builder()
        .cpu_time_us(0)
        .io_bytes(0)
        .io_wait_us(Some(500))
        .build();
    let current = ProgressSample::builder()
        .cpu_time_us(4_000)
        .io_bytes(100)
        .io_wait_us(Some(500))
        .build();
    let ratio = ratio_between(&previous, &current);
    log.record("ratio", &ratio);
    assert_eq!(ratio.basis, IoBasis::WaitSeconds);
    assert_eq!(ratio.io_wait_us, Some(0));
    assert_eq!(ratio.ratio, None);
}
