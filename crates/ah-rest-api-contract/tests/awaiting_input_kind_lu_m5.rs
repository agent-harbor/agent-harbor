// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the awaiting-input event carries its kind ("turn ended" or
//! "question pending") as a field, so a reader of the event can decide on it
//! without parsing the producer's label (`claude-stop-hook`,
//! `native-question:<n>`). This file proves the field's wire behaviour only.
//! That the runner's checkpoint detector reads it is not yet wired (see the
//! LU-M5 status in the milestone).
//!
//! Proves that the kind round-trips through JSON and SSZ, and that an event
//! written before the field existed reads back as `Unknown`, which a reader
//! must not treat as a turn end.

use ah_rest_api_contract::{AwaitingInputKind, SessionEvent};
use ssz::{Decode, Encode};

fn kind_of(event: &SessionEvent) -> AwaitingInputKind {
    match event {
        SessionEvent::SessionAwaitingInput(awaiting) => awaiting.kind,
        other => panic!("expected SessionAwaitingInput, got {other:?}"),
    }
}

#[test]
fn awaiting_input_kind_round_trips_through_json() {
    for kind in [
        AwaitingInputKind::TurnEnded,
        AwaitingInputKind::QuestionPending,
        AwaitingInputKind::Unknown,
    ] {
        let event =
            SessionEvent::session_awaiting_input_of("claude-stop-hook", kind, 1_700_000_000);
        let json = serde_json::to_value(&event).unwrap();
        let back: SessionEvent = serde_json::from_value(json).unwrap();
        assert_eq!(kind_of(&back), kind);
    }
}

#[test]
fn awaiting_input_kind_round_trips_through_ssz() {
    let event = SessionEvent::session_awaiting_input_of(
        "native-question:1",
        AwaitingInputKind::QuestionPending,
        1_700_000_000,
    );
    let bytes = event.as_ssz_bytes();
    let back = SessionEvent::from_ssz_bytes(&bytes).unwrap();
    assert_eq!(back, event);
    assert_eq!(kind_of(&back), AwaitingInputKind::QuestionPending);
}

/// A legacy event has no `kind` on the wire; it must read as `Unknown`, so an
/// old event never reads as a turn end.
#[test]
fn legacy_awaiting_input_without_kind_reads_as_unknown() {
    let legacy = serde_json::json!({
        "type": "session_awaiting_input",
        "request": "claude-stop-hook",
        "timestamp": 1_700_000_000u64,
    });
    let event: SessionEvent = serde_json::from_value(legacy).unwrap();
    assert_eq!(kind_of(&event), AwaitingInputKind::Unknown);
}

#[test]
fn legacy_constructor_names_no_kind() {
    let event = SessionEvent::session_awaiting_input("fr-1", 1);
    assert_eq!(kind_of(&event), AwaitingInputKind::Unknown);
}
