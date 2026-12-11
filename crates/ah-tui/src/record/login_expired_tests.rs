// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's side of NI-AREQ3 (`specs/Session-Activity-States.md`
//! § An expired login): an expired login parks at once with its own
//! refinement, and a login refusal the proxy passed on reaches the activity.
//! No mocks: the real state feed, tracker and passthrough feed.

use super::*;

/// NI-AREQ3: a login refusal the proxy passed on becomes a recorded
/// observation that carries its time, and, applied to the activity, makes
/// the turn end that follows an expired login, parked at once with its
/// refinement; the passthrough feed queues refusals for its next tick.
#[test]
fn a_proxy_login_refusal_makes_the_next_turn_end_an_expired_login() {
    let data = ah_core::expected_events_client::LoginRejectedData {
        session_id: Vec::new(),
        upstream_request_id: b"req-1".to_vec(),
        provider_host: b"api.anthropic.com".to_vec(),
        received_at_ns: 5_000_000_000,
    };
    let event = session_event_from_login_rejected(&data);
    assert_eq!(login_rejected_at(&event), Some(5_000));
    assert_eq!(
        login_rejected_at(&SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            r#"{"at_ms":5000}"#,
            5_000
        )),
        None,
        "another observation is not a refusal"
    );

    let followed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed), None)
        .expect("Claude Code with a watcher has a feed");
    let mut tracker = ah_agent_activity::ActivityTracker::new(
        ah_agent_activity::ClaudeTaskLedger::observability(),
    );
    tracker.apply(ah_agent_activity::Signal::TurnStarted);
    let _ = feed.publish(&tracker, 4_000);
    tracker.apply(ah_agent_activity::Signal::LoginRejected { at_ms: 5_000 });
    tracker.apply(ah_agent_activity::Signal::ParkedAt {
        kind: ah_agent_activity::ParkKind::TurnEnded,
        at_ms: 6_000,
    });
    let parked: Vec<_> = feed
        .publish(&tracker, 6_000)
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::SessionAwaitingInputKind(kind) => Some(kind.kind),
            _ => None,
        })
        .collect();
    assert_eq!(
        parked,
        vec![ah_rest_api_contract::AwaitingInputKind::LoginExpired]
    );

    let (sender, _receiver) = mpsc::channel(1);
    let passthrough = PassthroughFeed::new(sender, None);
    passthrough.clone().note_login_rejected(5_000);
    assert_eq!(
        passthrough.take_login_rejections(),
        vec![ah_agent_activity::Signal::LoginRejected { at_ms: 5_000 }]
    );
    assert!(
        passthrough.take_login_rejections().is_empty(),
        "drained once"
    );
}

/// NI-AREQ3 (`specs/Session-Activity-States.md` § An expired login): a
/// turn that ends on an expired login is parked at once, with the
/// `login_expired` refinement, and its published state names the reason;
/// an ordinary turn end keeps its `turn_ended` refinement.
#[test]
fn an_expired_login_parks_at_once_with_its_own_refinement() {
    let refinements = |events: &[SessionEvent]| -> Vec<ah_rest_api_contract::AwaitingInputKind> {
        events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::SessionAwaitingInputKind(kind) => Some(kind.kind),
                _ => None,
            })
            .collect()
    };
    let followed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed), None)
        .expect("Claude Code with a watcher has a feed");
    let mut tracker = ah_agent_activity::ActivityTracker::new(
        ah_agent_activity::ClaudeTaskLedger::observability(),
    );
    tracker.apply(ah_agent_activity::Signal::TurnStarted);
    let _ = feed.publish(&tracker, 1_000);
    tracker.apply(ah_agent_activity::Signal::ParkedAt {
        kind: ah_agent_activity::ParkKind::LoginExpired,
        at_ms: 2_000,
    });
    let events = feed.publish(&tracker, 2_000);
    assert_eq!(
        refinements(&events),
        vec![ah_rest_api_contract::AwaitingInputKind::LoginExpired],
        "parked at once, as an expired login"
    );
    assert!(events.iter().any(|event| matches!(event,
        SessionEvent::SessionActivityObservation(observation)
            if String::from_utf8_lossy(&observation.payload).contains(r#""reason":"login_expired""#))));

    // A plain turn end waits for the quiet period, and is a turn end.
    let followed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed), None)
        .expect("Claude Code with a watcher has a feed");
    let mut tracker = ah_agent_activity::ActivityTracker::new(
        ah_agent_activity::ClaudeTaskLedger::observability(),
    );
    tracker.apply(ah_agent_activity::Signal::TurnStarted);
    let _ = feed.publish(&tracker, 1_000);
    tracker.apply(ah_agent_activity::Signal::ParkedAt {
        kind: ah_agent_activity::ParkKind::TurnEnded,
        at_ms: 2_000,
    });
    assert!(refinements(&feed.publish(&tracker, 2_000)).is_empty());
    let later = 2_000 + ah_agent_activity::QUIET_PERIOD_MS;
    assert_eq!(
        refinements(&feed.publish(&tracker, later)),
        vec![ah_rest_api_contract::AwaitingInputKind::TurnEnded]
    );
}

/// NI-AREQ3 in remote mode: a remote proxy's request batch, as the device
/// relay forwards it (`specs/LLM-Traffic-Sources.md`), carries the refusals
/// the proxy passed on in its records marked `login_rejected`; the others,
/// and any other event, carry none.
#[test]
fn a_remote_proxy_batch_carries_its_login_refusals() {
    use ah_rest_api_contract::llm_traffic_sources::{
        ProxyRequestRecord, ProxyRequestsBatch, TrafficSourceEvent,
    };
    let record = |seq: u64, status: u16, login_rejected: bool| ProxyRequestRecord {
        seq,
        at: format!("2026-12-08T17:44:1{seq}.000Z"),
        status,
        login_rejected,
        ..ProxyRequestRecord::default()
    };
    let batch = TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
        capture_session_id: "cs-1".to_string(),
        records: vec![
            record(1, 200, false),
            record(2, 401, true),
            record(3, 401, false),
        ],
        is_final: false,
    })
    .to_event(Some("s-1"), 7);
    assert_eq!(login_rejections_of(&batch), vec![1_796_751_852_000]);
    assert!(
        login_rejections_of(&SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            r#"{"at_ms":5000}"#,
            5_000
        ))
        .is_empty()
    );
}
