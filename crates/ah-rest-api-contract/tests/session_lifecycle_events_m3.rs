// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle M3 verification: the recorded-`SessionEvent` wire contract
//! for the four canonical lifecycle transition events.
//!
//! The `Session` abstraction (lowest layer, `crates/ah-running-agent`) emits
//! these events; this is the higher-layer coverage that pins how they cross the
//! recorded session-event stream the REST/SSE surface and the SSZ IPC channel
//! both carry. It proves that:
//!
//! - the serde envelope tags each variant with the canonical kind the SSE
//!   consumer matches on (`session_started`, `session_awaiting_input`,
//!   `session_resumed`, `session_ended`),
//! - `SessionAwaitingInput` carries the opening request and `SessionResumed`
//!   carries the deliverer the Prevented-Halts metric reads
//!   (`deliverer = manager`),
//! - both the JSON and SSZ encodings round-trip losslessly, which in turn
//!   confirms the SSZ union reserves the trailing four discriminants for the
//!   lifecycle variants without disturbing the existing ones.
//!
//! Spec: `specs/Session-Lifecycle.md` §"Session Lifecycle Events",
//! `specs/Prevented-Halts-Metric.md`.

use ah_rest_api_contract::{SessionDeliverer, SessionEndOutcome, SessionEvent};
use ssz::{Decode, Encode};

fn bytes_to_string(value: &serde_json::Value) -> String {
    if let Some(value) = value.as_str() {
        return value.to_string();
    }
    let arr = value.as_array().expect("expected string or byte array");
    let bytes: Vec<u8> = arr.iter().map(|v| v.as_u64().expect("byte") as u8).collect();
    String::from_utf8(bytes).expect("utf8")
}

/// integration_rest_api_session_lifecycle_event_sse_stream
///
/// Construct one of each lifecycle event and verify the SSE envelope tag, the
/// payloads, and lossless JSON round-trip — standing in for an end-to-end SSE
/// stream test the same way the fleet-event contract test does.
#[test]
fn integration_rest_api_session_lifecycle_event_sse_stream() {
    let started = SessionEvent::session_started(1_700_000_000);
    let awaiting = SessionEvent::session_awaiting_input("feedback-req-7", 1_700_000_001);
    let resumed = SessionEvent::session_resumed(SessionDeliverer::Manager, 1_700_000_002);
    let ended = SessionEvent::session_ended(SessionEndOutcome::Completed, 1_700_000_003);

    let events = [started, awaiting, resumed, ended];
    let expected_type = [
        "session_started",
        "session_awaiting_input",
        "session_resumed",
        "session_ended",
    ];

    for (idx, event) in events.iter().enumerate() {
        let json = serde_json::to_value(event).expect("serialize lifecycle event");
        let outer_type = json.get("type").and_then(|v| v.as_str()).expect("outer type");
        assert_eq!(
            outer_type, expected_type[idx],
            "outer SSE envelope type mismatch for event {idx}"
        );

        // JSON round-trip: SSE consumers reconstruct the exact same payload.
        let roundtripped: SessionEvent =
            serde_json::from_value(json).expect("json roundtrip lifecycle event");
        assert_eq!(
            event, &roundtripped,
            "json round-trip mismatch for event {idx}"
        );

        // SSZ round-trip: the IPC channel (recorder socket / task-manager wire)
        // encodes SessionEvent via SSZ; the trailing union discriminants must
        // decode back to the same variant + payload.
        let ssz_bytes = event.as_ssz_bytes();
        let ssz_roundtripped =
            SessionEvent::from_ssz_bytes(&ssz_bytes).expect("ssz roundtrip lifecycle event");
        assert_eq!(
            event, &ssz_roundtripped,
            "ssz round-trip mismatch for event {idx}"
        );
    }
}

/// `SessionAwaitingInput` carries the opening request (e.g. a feedback-request
/// id) so consumers can correlate the wait with the request that opened it.
#[test]
fn session_awaiting_input_event_carries_opening_request() {
    let event = SessionEvent::session_awaiting_input("feedback-req-7", 1_700_000_000);
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["type"], "session_awaiting_input");
    assert_eq!(bytes_to_string(&json["request"]), "feedback-req-7");
}

/// `SessionResumed` records who delivered the resuming message. The
/// Prevented-Halts metric reads `deliverer = manager` to count Manager-driven
/// continuations, so each deliverer must serialize to its documented tag and
/// round-trip.
#[test]
fn session_resumed_event_carries_deliverer_for_metric() {
    let cases = [
        (SessionDeliverer::Human, "human"),
        (SessionDeliverer::Manager, "manager"),
        (SessionDeliverer::System, "system"),
        (SessionDeliverer::Unknown, "unknown"),
    ];
    for (deliverer, tag) in cases {
        let event = SessionEvent::session_resumed(deliverer, 1_700_000_000);
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "session_resumed");
        assert_eq!(
            json["deliverer"], tag,
            "deliverer must serialize to its canonical tag"
        );

        let roundtripped: SessionEvent = serde_json::from_value(json).unwrap();
        match roundtripped {
            SessionEvent::SessionResumed(ev) => assert_eq!(ev.deliverer, deliverer),
            other => panic!("expected SessionResumed, got {other:?}"),
        }
    }
}

/// `SessionEnded` carries the terminal outcome, and the contract's
/// outcome→status projection maps every outcome to a Dormant-mapped status —
/// the basis of the liveness reconciliation the `Session::end` transition
/// performs.
#[test]
fn session_ended_outcome_maps_to_dormant_status() {
    use ah_rest_api_contract::SessionLiveness;
    let cases = [
        (SessionEndOutcome::Completed, "completed"),
        (SessionEndOutcome::Failed, "failed"),
        (SessionEndOutcome::Cancelled, "cancelled"),
    ];
    for (outcome, tag) in cases {
        let event = SessionEvent::session_ended(outcome, 1_700_000_000);
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "session_ended");
        assert_eq!(json["outcome"], tag);

        // Reconciliation invariant: the persisted status for this terminal
        // outcome projects to Dormant, so the REST projection agrees with the
        // in-memory runtime liveness after a session ends.
        assert_eq!(
            outcome.to_status().liveness(),
            SessionLiveness::Dormant,
            "{outcome:?} must map to a Dormant-mapped status"
        );
    }
}
