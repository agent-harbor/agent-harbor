// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent is a POSIX shell script on a Unix PTY.
#![cfg(unix)]

//! Output a recorded agent produces faster than the consumer takes it is
//! bounded, and the agent's exit is still delivered.
//!
//! Before the fix the PTY reader fed an unbounded channel: a consumer that
//! rendered a full screen per chunk fell behind a chatty agent, the backlog
//! grew without limit (60,000 queued events and 386 MB after six minutes
//! under a 100 events/s stand-in), and the `Exit` event queued behind it was
//! not handled until the whole backlog had drained.
//!
//! * `queued_output_stays_bounded_and_exit_is_delivered_behind_a_slow_consumer`:
//!   the agent writes 24 MB and exits; the consumer takes a chunk per
//!   millisecond. The queued bytes never exceed the limit plus one chunk,
//!   every byte arrives in order, and `Exit` follows the last of them.
//! * `finalizing_a_session_that_stopped_taking_output_does_not_wait_on_the_reader`:
//!   the consumer stops taking events while the agent still has 8 MB to
//!   write (the operator quit, or Windows' exit watchdog ended the loop
//!   early). Finalizing frees the reader waiting for credit, so it reaches the
//!   PTY's end and is joined at once, instead of the join waiting out its
//!   five-second timeout and leaving the reader behind.
//!
//! @tag ah-recorder recorder-relay
//! @spec specs/ah-agent-record.md

use ah_recorder::{
    PTY_DATA_BACKLOG_LIMIT, PtyEvent, PtyRecorder, PtyRecorderConfig, RecordingSession,
};
use std::io::Write as _;
use std::time::{Duration, Instant};

const AGENT_BYTES: usize = 24 * 1024 * 1024;

#[tokio::test(flavor = "current_thread")]
async fn queued_output_stays_bounded_and_exit_is_delivered_behind_a_slow_consumer() {
    let name = "queued_output_stays_bounded_and_exit_is_delivered_behind_a_slow_consumer";
    let dir = std::env::temp_dir().join("ah_recorder_test_logs");
    std::fs::create_dir_all(&dir).expect("create log dir");
    let log_path = dir.join(format!("{name}-{}.log", std::process::id()));
    let mut log = std::fs::File::create(&log_path).expect("create log");

    let config = PtyRecorderConfig::default();
    let script = format!("head -c {AGENT_BYTES} /dev/zero | tr '\\0' x");
    let (mut recorder, rx) =
        PtyRecorder::spawn("sh", &["-c".to_string(), script], config).expect("spawn the agent");
    let writer = recorder.take_writer();
    let backlog = recorder.backlog();
    let (capture, killer, _controller) = recorder.start_capture_and_get_killer();
    let mut session = RecordingSession::new(writer, capture, killer, rx, None, None);
    session.attach_backlog(backlog);

    let started = Instant::now();
    // The queue is measured from the channel, not from the gate under test:
    // events waiting, times the average size of an event.
    let mut max_events = 0usize;
    let mut events = 0usize;
    let mut received = 0usize;
    let mut exit = None;
    while started.elapsed() < Duration::from_secs(120) {
        max_events = max_events.max(session.pending_events());
        match tokio::time::timeout(Duration::from_secs(10), session.next_event()).await {
            Ok(Some(PtyEvent::Data(data))) => {
                events += 1;
                // A PTY turns \n into \r\n: count only the payload bytes.
                received += data.iter().filter(|b| **b == b'x').count();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Ok(Some(PtyEvent::Exit { code, .. })) => {
                exit = Some(code);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let average_event = received.max(1) / events.max(1);
    let max_queued = max_events * average_event;
    writeln!(
        log,
        "received={received} events={events} max_events={max_events} max_queued={max_queued} exit={exit:?} elapsed={:?}",
        started.elapsed()
    )
    .ok();
    assert_eq!(
        exit,
        Some(Some(0)),
        "Exit was not delivered; log: {}",
        log_path.display()
    );
    assert_eq!(
        received,
        AGENT_BYTES,
        "output lost; log: {}",
        log_path.display()
    );
    assert!(
        max_queued <= 2 * PTY_DATA_BACKLOG_LIMIT,
        "queued {max_queued} bytes, over the {PTY_DATA_BACKLOG_LIMIT}-byte limit (twice it is allowed for the size estimate); log: {}",
        log_path.display()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn finalizing_a_session_that_stopped_taking_output_does_not_wait_on_the_reader() {
    let name = "finalizing_a_session_that_stopped_taking_output_does_not_wait_on_the_reader";
    let dir = std::env::temp_dir().join("ah_recorder_test_logs");
    std::fs::create_dir_all(&dir).expect("create log dir");
    let log_path = dir.join(format!("{name}-{}.log", std::process::id()));
    let mut log = std::fs::File::create(&log_path).expect("create log");

    let agent_bytes = 8 * 1024 * 1024;
    let script = format!("head -c {agent_bytes} /dev/zero | tr '\\0' x");
    let (mut recorder, rx) = PtyRecorder::spawn(
        "sh",
        &["-c".to_string(), script],
        PtyRecorderConfig::default(),
    )
    .expect("spawn the agent");
    let writer = recorder.take_writer();
    let backlog = recorder.backlog();
    let (capture, killer, _controller) = recorder.start_capture_and_get_killer();
    let mut session = RecordingSession::new(writer, capture, killer, rx, None, None);
    session.attach_backlog(backlog);

    // Take output until the gate is full, then stop taking it: the reader is
    // left waiting for credit with most of the agent's output still unread.
    let mut taken = 0usize;
    while taken < 64 * 1024 {
        match tokio::time::timeout(Duration::from_secs(10), session.next_event()).await {
            Ok(Some(PtyEvent::Data(data))) => taken += data.len(),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let fill_started = Instant::now();
    while session.pending_bytes() + 64 * 1024 < PTY_DATA_BACKLOG_LIMIT
        && fill_started.elapsed() < Duration::from_secs(30)
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let pending = session.pending_bytes();

    let started = Instant::now();
    let finalized = session.finalize().await;
    let elapsed = started.elapsed();
    writeln!(
        log,
        "taken={taken} pending_at_stop={pending} finalize={elapsed:?} result={finalized:?}"
    )
    .ok();
    assert!(
        pending + 64 * 1024 >= PTY_DATA_BACKLOG_LIMIT,
        "the gate never filled ({pending} bytes pending); log: {}",
        log_path.display()
    );
    finalized.expect("finalize");
    assert!(
        elapsed < Duration::from_secs(3),
        "finalize took {elapsed:?}: it waited on a reader stuck behind the gate; log: {}",
        log_path.display()
    );
}
