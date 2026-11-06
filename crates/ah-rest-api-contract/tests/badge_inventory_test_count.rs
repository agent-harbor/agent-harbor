// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges: the wire contract of an unknown test count.
//!
//! `SessionRepoInventorySample.tracked_test_count` is optional (operator
//! decision of 2026-11-04): a count that no test catalog or session test
//! runner reported is unknown, and unknown must stay distinguishable from a
//! reported 0 in both encodings the event crosses — the JSON of the durable
//! `session_events` log and SSE, and the SSZ of `.ahr` payloads and IPC.
//! These tests pin both, and that the variant keeps its SSZ union index.
//! Nothing is mocked: they encode and decode real contract values.
//!
//! Spec: `specs/Public-Telemetry-Badges.md` § "Recorded `.ahr` Event Payloads".

use ah_rest_api_contract::{SessionEvent, SessionRepoInventorySampleEvent};
use ssz::{Decode, Encode};

/// The SSZ union index of `SessionRepoInventorySample`, published by badge
/// M1 (the variants are appended after every earlier one).
const INVENTORY_SAMPLE_UNION_INDEX: u8 = 46;

fn sample(tests: Option<u64>) -> SessionEvent {
    SessionEvent::SessionRepoInventorySample(SessionRepoInventorySampleEvent {
        session_id: b"ses-inventory".to_vec(),
        repo_fingerprint: "d".repeat(64).into_bytes(),
        tracked_code_loc: 120,
        tracked_doc_loc: 30,
        tracked_test_count: tests,
        timestamp: 1_700_000_000,
    })
}

#[test]
fn unknown_test_count_is_absent_in_json_and_zero_is_present() {
    let unknown = serde_json::to_value(sample(None)).expect("json");
    assert!(
        unknown.get("tracked_test_count").is_none(),
        "an unknown count is omitted, never 0 or a placeholder: {unknown}"
    );
    let zero = serde_json::to_value(sample(Some(0))).expect("json");
    assert_eq!(zero["tracked_test_count"], serde_json::json!(0));

    for tests in [None, Some(0), Some(17)] {
        let event = sample(tests);
        let json = serde_json::to_string(&event).expect("json");
        let back: SessionEvent = serde_json::from_str(&json).expect("decode");
        assert_eq!(back, event, "JSON round trip of {tests:?}");
    }
    // A payload that carries no field decodes as unknown.
    let mut absent = serde_json::to_value(sample(Some(5))).expect("json");
    absent.as_object_mut().expect("object").remove("tracked_test_count");
    let back: SessionEvent = serde_json::from_value(absent).expect("decode");
    assert_eq!(back, sample(None));
}

#[test]
fn unknown_test_count_round_trips_ssz_distinct_from_zero() {
    let unknown = sample(None).as_ssz_bytes();
    let zero = sample(Some(0)).as_ssz_bytes();
    assert_ne!(unknown, zero, "unknown and 0 encode differently");
    for bytes in [&unknown, &zero] {
        assert_eq!(
            bytes[0], INVENTORY_SAMPLE_UNION_INDEX,
            "the variant keeps its published union index"
        );
    }
    for tests in [None, Some(0), Some(17)] {
        let event = sample(tests);
        let back = SessionEvent::from_ssz_bytes(&event.as_ssz_bytes()).expect("ssz decode");
        assert_eq!(back, event, "SSZ round trip of {tests:?}");
    }
}

#[test]
fn the_test_count_label_never_renders_unknown_as_zero() {
    let label = |tests| match sample(tests) {
        SessionEvent::SessionRepoInventorySample(e) => e.test_count_label(),
        _ => unreachable!(),
    };
    assert_eq!(label(None), "tests unknown");
    assert_eq!(label(Some(0)), "0 tests");
    assert_eq!(label(Some(3)), "3 tests");
}
