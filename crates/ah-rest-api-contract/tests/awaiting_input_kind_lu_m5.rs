// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5: the wait's kind ("turn ended" or "question pending") travels as its
//! own union variant, `SessionAwaitingInputKind`, appended after every earlier
//! variant. The legacy `SessionAwaitingInput` keeps its pre-LU-M5 SSZ layout,
//! so an older peer decodes every park, and the kind only refines it.
//!
//! Live upgrades mix builds, so these tests pin the compatibility rules
//! themselves: the legacy bytes do not change, the kind variant round-trips,
//! and producers emit the legacy event before its kind.

use ah_rest_api_contract::{AwaitingInputKind, SessionEvent};
use ssz::{Decode, Encode};

/// The SSZ encoding of `SessionEvent::session_awaiting_input("fr-1", 7)` as it
/// was before LU-M5 added the kind. A change to this vector breaks every peer
/// built before the change.
const LEGACY_AWAITING_INPUT_SSZ: &[u8] =
    &[21, 12, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 102, 114, 45, 49];

#[test]
fn legacy_awaiting_input_bytes_still_decode_and_are_unchanged() {
    let event = SessionEvent::session_awaiting_input("fr-1", 7);
    let bytes = event.as_ssz_bytes();
    assert_eq!(
        bytes, LEGACY_AWAITING_INPUT_SSZ,
        "legacy SSZ layout changed"
    );
    assert_eq!(
        SessionEvent::from_ssz_bytes(LEGACY_AWAITING_INPUT_SSZ).unwrap(),
        event
    );
}

#[test]
fn awaiting_input_kind_round_trips_through_json_and_ssz() {
    for kind in [
        AwaitingInputKind::TurnEnded,
        AwaitingInputKind::QuestionPending,
        AwaitingInputKind::Unknown,
    ] {
        let event =
            SessionEvent::session_awaiting_input_kind("claude-stop-hook", kind, 1_700_000_000);

        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "session_awaiting_input_kind");
        let back: SessionEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);

        let bytes = event.as_ssz_bytes();
        assert_eq!(SessionEvent::from_ssz_bytes(&bytes).unwrap(), event);
    }
}

/// The kind variant is the last union member. Its selector is a new index, so
/// it must not be the legacy awaiting variant's index.
#[test]
fn kind_variant_does_not_collide_with_the_legacy_selector() {
    let legacy = SessionEvent::session_awaiting_input("fr-1", 7).as_ssz_bytes();
    let kind = SessionEvent::session_awaiting_input_kind("fr-1", AwaitingInputKind::TurnEnded, 7)
        .as_ssz_bytes();
    assert_ne!(legacy[0], kind[0]);
}

/// Producers emit the legacy park first, then its kind. A peer that predates
/// the kind drops only the second event, so every park it sees is unchanged.
#[test]
fn awaiting_input_pair_emits_the_legacy_park_first() {
    let pair = SessionEvent::awaiting_input_pair(
        "claude-stop-hook",
        AwaitingInputKind::TurnEnded,
        1_700_000_000,
    );
    assert_eq!(pair.len(), 2);
    assert!(matches!(pair[0], SessionEvent::SessionAwaitingInput(_)));
    match &pair[1] {
        SessionEvent::SessionAwaitingInputKind(kind) => {
            assert_eq!(kind.kind, AwaitingInputKind::TurnEnded);
            assert_eq!(kind.request, b"claude-stop-hook");
        }
        other => panic!("expected the kind refinement, got {other:?}"),
    }
}

/// A legacy event read from JSON that carries no kind is a park with no kind:
/// it decodes, and no kind event is implied.
#[test]
fn legacy_awaiting_input_json_decodes_without_a_kind() {
    let legacy = serde_json::json!({
        "type": "session_awaiting_input",
        "request": "claude-stop-hook",
        "timestamp": 1_700_000_000u64,
    });
    let event: SessionEvent = serde_json::from_value(legacy).unwrap();
    assert!(matches!(event, SessionEvent::SessionAwaitingInput(_)));
}
