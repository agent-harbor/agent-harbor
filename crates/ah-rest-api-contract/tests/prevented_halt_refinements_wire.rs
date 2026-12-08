// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics M7 D2: the reason of an absorbed hold
//! (`ProxyRateLimitAbsorbedReason`) and the kind of a resume
//! (`SessionResumedKind`) travel as their own union variants, appended after
//! every earlier one, because `ProxyRateLimitAbsorbed` and `SessionResumed`
//! shipped in fleet pins and keep their SSZ layouts (`specs/Session-Events.md`
//! § Wire compatibility of the SSZ union, rules 1–3).
//!
//! Live upgrades mix builds, so these vectors pin what each side relies on:
//! the bytes a pinned build wrote for the two refined events still decode, and
//! this build still writes them; the refinements' own bytes are fixed; and
//! producers write the refined event before its refinement, so a peer that
//! predates the refinement drops only that. `session_event_wire_golden.rs`
//! pins the union as a whole.
//!
//! No mocks: the real contract types and their real SSZ derives.

use ah_rest_api_contract::{
    AwaitingInputKind, ProxyHoldReason, SessionDeliverer, SessionEvent,
    SessionProxyRateLimitAbsorbedEvent, SessionResumedEvent,
};
use ssz::{Decode, Encode};

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

/// The bytes fleet pin 11 (build efe2c0ec9c0) wrote for its golden sample of
/// `ProxyRateLimitAbsorbed`, copied from `fixtures/session_event_ssz_golden.txt`.
const PINNED_ABSORBED: &str =
    "19180000007d0000007e000000000000007f00000000000000757073747265616d5f726571756573745f6964";

/// The bytes the same build wrote for its golden sample of `SessionResumed`.
const PINNED_RESUMED: &str = "160311000000200000007400000000000000017061727469636970616e745f6964016173736f6369617465645f6163636f756e74";

/// An absorbed hold and a resume recorded before the refinements existed
/// decode to the same events, and this build writes them to the same bytes:
/// the refinements changed neither layout.
#[test]
fn pinned_absorbed_hold_and_resume_bytes_are_unchanged() {
    let absorbed = SessionEvent::ProxyRateLimitAbsorbed(SessionProxyRateLimitAbsorbedEvent {
        upstream_request_id: b"upstream_request_id".to_vec(),
        attempts: 125,
        cumulative_wait_ms: 126,
        timestamp: 127,
    });
    let resumed = SessionEvent::SessionResumed(SessionResumedEvent {
        deliverer: SessionDeliverer::Unknown,
        participant_id: Some(b"participant_id".to_vec()),
        associated_account: Some(b"associated_account".to_vec()),
        timestamp: 116,
    });
    for (pinned, event) in [(PINNED_ABSORBED, absorbed), (PINNED_RESUMED, resumed)] {
        let bytes = from_hex(pinned);
        assert_eq!(
            SessionEvent::from_ssz_bytes(&bytes).expect("the pinned bytes decode"),
            event
        );
        assert_eq!(
            event.as_ssz_bytes(),
            bytes,
            "this build writes the pinned bytes"
        );
    }
}

/// The SSZ selector of the last variant published before the refinements
/// (`CommandReturned`, appended after `RunnerReport` together with
/// `SessionAccountHandoff` and `CommandHandedToPerson`): the refinements come
/// right after it, at selectors 65 and 66.
fn command_returned_selector() -> u8 {
    SessionEvent::CommandReturned(ah_rest_api_contract::SessionCommandReturnedEvent::default())
        .as_ssz_bytes()[0]
}

/// The refinements' bytes, laid out by hand from the SSZ rules
/// (<https://github.com/ethereum/consensus-specs/blob/dev/ssz/simple-serialize.md>):
/// the union selector, then the container's fixed part (a 4-byte offset for
/// each variable-size field, fixed-size fields in place, little-endian) and
/// its variable part.
#[test]
fn refinement_bytes_are_pinned() {
    let reason =
        SessionEvent::proxy_rate_limit_absorbed_reason("req-1", ProxyHoldReason::Overload, 0x0102);
    assert_eq!(
        command_returned_selector(),
        64,
        "CommandReturned's selector"
    );
    let mut expected = vec![command_returned_selector() + 1];
    // Fixed part: offset of `upstream_request_id` (13 = 4 + 1 + 8), the
    // reason's tag (`Overload` = 1), the timestamp.
    expected.extend([13, 0, 0, 0]);
    expected.push(1);
    expected.extend(0x0102u64.to_le_bytes());
    expected.extend(b"req-1");
    assert_eq!(
        reason.as_ssz_bytes(),
        expected,
        "ProxyRateLimitAbsorbedReason"
    );
    assert_eq!(
        SessionEvent::from_ssz_bytes(&expected).expect("decodes"),
        reason
    );

    let kind = SessionEvent::session_resumed_kind(AwaitingInputKind::QuestionPending, 0x0304);
    let mut expected = vec![command_returned_selector() + 2];
    // `AwaitingInputKind::QuestionPending` is tag 1.
    expected.push(1);
    expected.extend(0x0304u64.to_le_bytes());
    assert_eq!(kind.as_ssz_bytes(), expected, "SessionResumedKind");
    assert_eq!(
        SessionEvent::from_ssz_bytes(&expected).expect("decodes"),
        kind
    );

    // The rate-limit tag is 0, and the JSON names are the snake_case ones.
    let rate_limit =
        SessionEvent::proxy_rate_limit_absorbed_reason("r", ProxyHoldReason::RateLimit, 1);
    assert_eq!(rate_limit.as_ssz_bytes()[5], 0);
    let json = serde_json::to_value(&rate_limit).expect("json");
    assert_eq!(json["type"], "proxy_rate_limit_absorbed_reason");
    assert_eq!(json["reason"], "rate_limit");
    assert_eq!(json["upstreamRequestId"], "r");
    let back: SessionEvent = serde_json::from_value(json).expect("json decodes");
    assert_eq!(back, rate_limit);
    let json = serde_json::to_value(&kind).expect("json");
    assert_eq!(json["type"], "session_resumed_kind");
    assert_eq!(json["kind"], "question_pending");
}

/// Producers write the refined event first and its refinement second, with
/// the identity a reader matches them by: the request id for a hold, the
/// resume's own timestamp for a resume.
#[test]
fn producers_write_the_refined_event_first() {
    let hold = SessionEvent::proxy_rate_limit_absorbed_pair(
        "req-7",
        6,
        3150,
        ProxyHoldReason::Overload,
        9,
    );
    match hold.as_slice() {
        [
            SessionEvent::ProxyRateLimitAbsorbed(held),
            SessionEvent::ProxyRateLimitAbsorbedReason(reason),
        ] => {
            assert_eq!(held.upstream_request_id, b"req-7");
            assert_eq!((held.attempts, held.cumulative_wait_ms), (6, 3150));
            assert_eq!(reason.upstream_request_id, b"req-7");
            assert_eq!(reason.reason, ProxyHoldReason::Overload);
        }
        other => panic!("expected the hold, then its reason: {other:?}"),
    }

    let resume = SessionEvent::session_resumed_pair(
        SessionEvent::session_resumed(SessionDeliverer::Manager, 77),
        AwaitingInputKind::TurnEnded,
    );
    match resume.as_slice() {
        [
            SessionEvent::SessionResumed(resumed),
            SessionEvent::SessionResumedKind(kind),
        ] => {
            assert_eq!(resumed.deliverer, SessionDeliverer::Manager);
            assert_eq!(kind.timestamp, resumed.timestamp);
            assert_eq!(kind.kind, AwaitingInputKind::TurnEnded);
        }
        other => panic!("expected the resume, then its kind: {other:?}"),
    }
    // Anything else is returned alone.
    let alone = SessionEvent::session_resumed_pair(
        SessionEvent::session_started(1),
        AwaitingInputKind::TurnEnded,
    );
    assert_eq!(alone, vec![SessionEvent::session_started(1)]);
}
