// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mixed builds (Live-Upgrades.md, LU-AREQ7): a recorder built from commit
//! d1cc792b carries the awaiting-input kind as a third field of
//! `SessionAwaitingInputEvent`. The daemon that replaced it reads the two-field
//! layout. The sequence frame must still decode, so the park and its kind are
//! not dropped.
//!
//! Reproduces the fleet's `OffsetSkipsVariableBytes(13)` on gpu-server-001.

use ah_core::task_manager_wire::SessionEventSeqPayload;
use ah_rest_api_contract::{AwaitingInputKind, SessionEvent};
use ssz::Encode;
use ssz_derive::Encode as SszEncodeDerive;

/// The awaiting-input event as build d1cc792b encoded it: three fields.
#[derive(SszEncodeDerive)]
struct LegacyAwaitingInputEvent {
    request: Vec<u8>,
    timestamp: u64,
    kind: AwaitingInputKind,
}

/// The SSZ bytes of a `SessionEvent` the old build wrote: the union selector of
/// the awaiting variant, then the legacy struct.
fn legacy_awaiting_bytes(request: &str, kind: AwaitingInputKind, timestamp: u64) -> Vec<u8> {
    let selector = SessionEvent::session_awaiting_input("probe", 0).as_ssz_bytes()[0];
    let body = LegacyAwaitingInputEvent {
        request: request.as_bytes().to_vec(),
        timestamp,
        kind,
    }
    .as_ssz_bytes();
    let mut bytes = vec![selector];
    bytes.extend(body);
    bytes
}

#[test]
fn the_current_decoder_cannot_read_the_three_field_layout() {
    // Reproduction: this is the failure the daemon logged.
    let payload = SessionEventSeqPayload {
        seq: 1,
        event_bytes: legacy_awaiting_bytes("claude-stop-hook", AwaitingInputKind::TurnEnded, 7),
    };
    assert!(
        matches!(
            payload.decode_event(),
            Err(ssz::DecodeError::OffsetSkipsVariableBytes(13))
        ),
        "the fleet logged OffsetSkipsVariableBytes(13)"
    );
}

#[test]
fn a_three_field_awaiting_input_from_an_older_build_still_decodes() {
    let payload = SessionEventSeqPayload {
        seq: 1,
        event_bytes: legacy_awaiting_bytes("claude-stop-hook", AwaitingInputKind::TurnEnded, 7),
    };
    let events = payload.decode_events().expect("the older build's park decodes");
    assert_eq!(events.len(), 2, "the park and its kind: {events:?}");
    assert!(
        matches!(&events[0], SessionEvent::SessionAwaitingInput(park)
        if park.request == b"claude-stop-hook" && park.timestamp == 7)
    );
    assert!(
        matches!(&events[1], SessionEvent::SessionAwaitingInputKind(kind)
        if kind.kind == AwaitingInputKind::TurnEnded)
    );
}

#[test]
fn current_frames_still_decode_to_one_event() {
    let current = SessionEvent::session_awaiting_input("fr-1", 9);
    let payload = SessionEventSeqPayload::new(2, &current);
    assert_eq!(
        payload.decode_events().expect("current frames decode"),
        vec![current]
    );
}
