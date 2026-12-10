// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lowest-layer verification for Session-Lifecycle M3: the canonical
//! lifecycle transition events the [`Session`] abstraction emits.
//!
//! Validates `specs/Session-Lifecycle.md` (Session Lifecycle Events) and
//! the M3 milestone in `milestones/Session-Lifecycle.milestones.org`.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/Session-Lifecycle.md

use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_running_agent::mock::MockRunningAgent;
use ah_running_agent::{
    Session, SessionDeliverer, SessionEndOutcome, SessionLifecycleSink, SessionLiveness,
    SharedRunningAgent,
};

/// An in-memory lifecycle sink that records every emitted event and every
/// persisted status, in order. Mocks only the persistence boundary — the
/// `Session` state machine under test runs for real.
#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<(String, SessionEvent)>>,
    statuses: Mutex<Vec<(String, SessionStatus)>>,
}

impl RecordingSink {
    fn events(&self) -> Vec<SessionEvent> {
        self.events.lock().unwrap().iter().map(|(_, e)| e.clone()).collect()
    }

    fn statuses(&self) -> Vec<SessionStatus> {
        self.statuses.lock().unwrap().iter().map(|(_, s)| s.clone()).collect()
    }
}

impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, session_id: &str, event: SessionEvent) {
        self.events.lock().unwrap().push((session_id.to_string(), event));
    }

    fn persist_status(&self, session_id: &str, status: SessionStatus) {
        self.statuses.lock().unwrap().push((session_id.to_string(), status));
    }
}

fn mock_agent(session_id: &str) -> SharedRunningAgent {
    Arc::new(MockRunningAgent::new(session_id, vec![]))
}

/// `SessionStarted` / `SessionAwaitingInput` / `SessionResumed` / `SessionEnded`
/// are emitted at the matching `Session` state transitions, each carrying its
/// documented payload, and in the order the transitions occur.
#[tokio::test]
async fn test_lifecycle_events_emitted_on_transitions() {
    let sink = Arc::new(RecordingSink::default());

    // A session begins dormant (durable identity, no live process).
    let mut session = Session::dormant("sess-m3");
    session.set_lifecycle_sink(sink.clone());
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);

    // First live process starts -> SessionStarted, liveness Live.
    session.start(mock_agent("sess-m3"));
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // Session parks awaiting input -> SessionAwaitingInput carrying the opening
    // request (e.g. a feedback-request id), liveness Dormant.
    session.await_input("feedback-req-42");
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);

    // A delivered message resumes it -> SessionResumed (deliverer), Resuming.
    session.resume(SessionDeliverer::Human);
    assert_eq!(session.liveness().await, SessionLiveness::Resuming);
    // The freshly materialized handle is adopted; this does NOT re-emit
    // SessionStarted (start-of-life happens exactly once).
    session.adopt(mock_agent("sess-m3"));
    assert_eq!(session.liveness().await, SessionLiveness::Live);

    // The session terminates -> SessionEnded carrying the outcome.
    session.end(SessionEndOutcome::Completed);
    assert_eq!(session.liveness().await, SessionLiveness::Dormant);

    // The four lifecycle events in transition order, with payloads. The park
    // also carries its kind (LU-M5): the refinement follows the park it refines.
    let events = sink.events();
    assert_eq!(
        events.len(),
        5,
        "expected 5 lifecycle events, got {events:?}"
    );

    match &events[0] {
        SessionEvent::SessionStarted(_) => {}
        other => panic!("event[0] expected SessionStarted, got {other:?}"),
    }
    match &events[1] {
        SessionEvent::SessionAwaitingInput(e) => {
            assert_eq!(
                String::from_utf8_lossy(&e.request),
                "feedback-req-42",
                "SessionAwaitingInput must carry the opening request id"
            );
        }
        other => panic!("event[1] expected SessionAwaitingInput, got {other:?}"),
    }
    match &events[2] {
        SessionEvent::SessionAwaitingInputKind(e) => {
            assert_eq!(
                e.kind,
                ah_rest_api_contract::AwaitingInputKind::QuestionPending
            );
        }
        other => panic!("event[2] expected SessionAwaitingInputKind, got {other:?}"),
    }
    match &events[3] {
        SessionEvent::SessionResumed(e) => {
            assert_eq!(e.deliverer, SessionDeliverer::Human);
        }
        other => panic!("event[3] expected SessionResumed, got {other:?}"),
    }
    match &events[4] {
        SessionEvent::SessionEnded(e) => {
            assert_eq!(e.outcome, SessionEndOutcome::Completed);
        }
        other => panic!("event[3] expected SessionEnded, got {other:?}"),
    }

    // Timestamps are populated and monotonically non-decreasing.
    let timestamps: Vec<u64> = events.iter().map(SessionEvent::timestamp).collect();
    assert!(
        timestamps.iter().all(|&t| t > 0),
        "timestamps must be set: {timestamps:?}"
    );
    assert!(
        timestamps.windows(2).all(|w| w[0] <= w[1]),
        "lifecycle timestamps must be non-decreasing: {timestamps:?}"
    );

    // Reconciliation: each emitting transition persisted a status whose
    // liveness projection matches the new in-memory liveness, so the REST
    // projection can never diverge from the runtime on these transitions.
    let statuses = sink.statuses();
    assert_eq!(
        statuses,
        vec![
            SessionStatus::Running,   // start  -> Live
            SessionStatus::Paused,    // await  -> Dormant
            SessionStatus::Resuming,  // resume -> Resuming
            SessionStatus::Completed, // end   -> Dormant
        ],
        "each transition must persist its liveness-matching status"
    );
    assert_eq!(statuses[0].liveness(), SessionLiveness::Live);
    assert_eq!(statuses[1].liveness(), SessionLiveness::Dormant);
    assert_eq!(statuses[2].liveness(), SessionLiveness::Resuming);
    assert_eq!(statuses[3].liveness(), SessionLiveness::Dormant);
}

/// `SessionResumed` records whether a human, the Manager, or the system
/// delivered the resuming message — the field the Prevented-Halts metric reads
/// to count Manager-driven continuations.
#[tokio::test]
async fn test_resumed_event_carries_deliverer() {
    for deliverer in [
        SessionDeliverer::Human,
        SessionDeliverer::Manager,
        SessionDeliverer::System,
    ] {
        let sink = Arc::new(RecordingSink::default());
        let mut session = Session::dormant("sess-deliverer");
        session.set_lifecycle_sink(sink.clone());

        // Park, then resume with the deliverer under test.
        session.start(mock_agent("sess-deliverer"));
        session.await_input("req-1");
        session.resume(deliverer);

        let resumed = sink
            .events()
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::SessionResumed(ev) => Some(ev),
                _ => None,
            })
            .expect("a SessionResumed event must be emitted on resume");
        assert_eq!(
            resumed.deliverer, deliverer,
            "SessionResumed must record the {deliverer:?} deliverer"
        );
    }
}

/// A `SessionEnded` transition reconciles the two liveness derivations: it
/// persists a `Dormant`-mapped status so the REST projection agrees with the
/// in-memory runtime liveness even though the process is still attached as a
/// (now-dead) handle. This is the M0-review carry-over the M3 event-emission
/// path owns.
#[tokio::test]
async fn test_session_ended_persists_dormant_mapped_status() {
    for outcome in [
        SessionEndOutcome::Completed,
        SessionEndOutcome::Failed,
        SessionEndOutcome::Cancelled,
    ] {
        let sink = Arc::new(RecordingSink::default());
        let mut session = Session::dormant("sess-end");
        session.set_lifecycle_sink(sink.clone());
        session.start(mock_agent("sess-end"));

        session.end(outcome);

        // In-memory liveness is Dormant ...
        assert_eq!(session.liveness().await, SessionLiveness::Dormant);
        // ... and the persisted status projects to the same Dormant liveness,
        // so the REST projection cannot report Live after the session ended.
        let last_status = sink.statuses().last().expect("end persists a status").clone();
        assert_eq!(last_status, outcome.to_status());
        assert_eq!(
            last_status.liveness(),
            SessionLiveness::Dormant,
            "{outcome:?} must persist a Dormant-mapped status"
        );
    }
}

/// Session-Analytics M7 D2: a Manager resume that ends a park records what it
/// ended, right after it and with its timestamp (`SessionResumedKind`), so the
/// prevented-halts metric tells a question the Manager answered
/// (`manager.answer`) from a turn end it followed (`manager.continue`). A
/// person's resume records no kind (it is no prevented halt), and a wait
/// marked without a kind records none either: the resume alone counts as the
/// continuation it proves.
#[tokio::test]
async fn a_manager_resume_records_the_wait_it_ended() {
    use ah_rest_api_contract::AwaitingInputKind;
    let kinds_after_resume =
        |events: &[SessionEvent]| -> Vec<(SessionDeliverer, Option<AwaitingInputKind>)> {
            events
                .iter()
                .enumerate()
                .filter_map(|(at, event)| match event {
                    SessionEvent::SessionResumed(resumed) => Some((
                        resumed.deliverer,
                        match events.get(at + 1) {
                            Some(SessionEvent::SessionResumedKind(kind)) => {
                                assert_eq!(kind.timestamp, resumed.timestamp, "same timestamp");
                                Some(kind.kind)
                            }
                            _ => None,
                        },
                    )),
                    _ => None,
                })
                .collect()
        };

    // Parked on a question, resumed by the Manager.
    let sink = Arc::new(RecordingSink::default());
    let mut session = Session::live("sess-kind", mock_agent("sess-kind"));
    session.set_lifecycle_sink(sink.clone());
    session.await_input("fr-1");
    session.resume(SessionDeliverer::Manager);
    // Parked again, resumed by a person.
    session.adopt(mock_agent("sess-kind"));
    session.await_input("fr-2");
    session.resume(SessionDeliverer::Human);
    // A wait marked without a kind, resumed by the Manager.
    session.adopt(mock_agent("sess-kind"));
    session.set_awaiting_input(true);
    session.resume(SessionDeliverer::Manager);
    assert_eq!(
        kinds_after_resume(&sink.events()),
        vec![
            (
                SessionDeliverer::Manager,
                Some(AwaitingInputKind::QuestionPending)
            ),
            (SessionDeliverer::Human, None),
            (SessionDeliverer::Manager, None),
        ]
    );
    assert!(
        !sink
            .events()
            .iter()
            .any(|e| matches!(e, SessionEvent::SessionResumedKind(k) if k.kind == AwaitingInputKind::Unknown)),
        "an unknown kind is never recorded"
    );
}
