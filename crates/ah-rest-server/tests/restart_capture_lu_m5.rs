// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: an unplanned restart's capture (Live-Upgrades.md § The restart capture).
//! The resume records `session.restart.capture` built from the last activity
//! snapshot the session wrote into its history, marked stale with its age.

use ah_agent_activity::{CAPTURE_EVENT, SNAPSHOT_EVENT};
use ah_rest_api_contract::SessionEvent;
use ah_rest_server::resume_machinery::restart_capture_events;

fn capture_payload(events: &[SessionEvent]) -> serde_json::Value {
    let event = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::SessionActivityObservation(obs)
                if obs.name.as_slice() == CAPTURE_EVENT.as_bytes() =>
            {
                Some(obs.payload.clone())
            }
            _ => None,
        })
        .expect("the resume records a restart capture");
    serde_json::from_slice(&event).expect("the capture is JSON")
}

#[test]
fn unplanned_restart_captures_the_last_snapshot_marked_stale() {
    let snapshot = ah_agent_activity::snapshot_json(&ah_agent_activity::ActivityRecord::idle());
    let history = vec![SessionEvent::session_activity_observation(
        SNAPSHOT_EVENT,
        snapshot,
        1_000_000,
    )];
    let events = restart_capture_events(&history, "claude", 1_042_000);
    let capture = capture_payload(&events);
    assert_eq!(capture["cause"], "recovery");
    assert_eq!(capture["stale"]["age_ms"], 42_000);
}

#[test]
fn a_session_with_no_snapshot_captures_unobservable_not_empty() {
    let events = restart_capture_events(&[], "claude", 1_042_000);
    let capture = capture_payload(&events);
    assert_eq!(capture["background"], "unobservable");
    assert!(capture.get("stale").is_none());
}
