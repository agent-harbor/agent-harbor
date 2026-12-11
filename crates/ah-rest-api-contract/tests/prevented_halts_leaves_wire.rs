// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Analytics M7 D3: the published prevented-halts level carries its
//! leaves (`specs/Prevented-Halts-Metric.md` § "Publication of the leaves":
//! `SessionEvent::PreventedHalts { count, leaves, timestamp }`, `leaves` the
//! non-zero `(leaf key, count)` pairs and `count` their sum).
//!
//! `PreventedHalts` has shipped in no fleet pin (it is absent from
//! `fixtures/session_event_ssz_golden.txt` and
//! `fixtures/session_event_variant_order.txt`), so `Session-Events.md` § Wire
//! compatibility of the SSZ union, rule 2 does not freeze its layout and the
//! field is added to the variant itself. What these vectors pin:
//!
//! - **JSON, older reader.** A reader built before the field (the pre-D3
//!   struct, reproduced below, and the WebUI's `readPreventedHaltsPublication`,
//!   which reads `type` and `count`) decodes a publication that carries
//!   `leaves` and sees the same count: the field is ignored, not refused.
//! - **JSON, older writer.** A publication written without `leaves` still
//!   decodes, with no leaves.
//! - **SSZ.** The new layout's bytes, laid out by hand from the SSZ rules
//!   (<https://github.com/ethereum/consensus-specs/blob/dev/ssz/simple-serialize.md>),
//!   and the round trip through them.
//!
//! The publications are built from their JSON form, so the vectors state the
//! wire shape a client sees rather than a Rust constructor's.
//!
//! No mocks: the real contract types and their real serde / SSZ derives.

use ah_rest_api_contract::SessionEvent;
use serde::Deserialize;
use serde_json::json;
use ssz::{Decode, Encode};

/// A publication of three episodes in two leaves, in its JSON form, as the
/// hosts publish it: leaves in the order of the leaf table.
fn publication_json() -> serde_json::Value {
    json!({
        "type": "prevented_halts",
        "count": 3,
        "leaves": [
            { "leaf": "proxy.overload", "count": 2 },
            { "leaf": "safety.prompt", "count": 1 },
        ],
        "timestamp": 7,
    })
}

/// The publication as the contract decodes it.
fn publication() -> SessionEvent {
    serde_json::from_value(publication_json()).expect("the publication decodes")
}

/// The pre-D3 publication, as a build from before the leaves decodes it: the
/// contract's `SessionPreventedHaltsEvent { count, timestamp }` (camelCase,
/// no `deny_unknown_fields`) inside the internally tagged `SessionEvent`.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct PreD3Publication {
    count: u64,
    timestamp: u64,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
enum PreD3SessionEvent {
    PreventedHalts(PreD3Publication),
}

/// What this build writes for the publication is what a reader that ignores
/// `leaves` decodes to the same count and timestamp, and the leaves it writes
/// are the ones it was given, in their order.
#[test]
fn an_older_reader_that_ignores_leaves_still_decodes_the_publication() {
    let written = serde_json::to_value(publication()).expect("the publication encodes");
    assert_eq!(
        written["leaves"],
        publication_json()["leaves"],
        "this build writes the leaves, in the order given: {written}"
    );
    let older: PreD3SessionEvent =
        serde_json::from_value(written.clone()).expect("the pre-D3 reader decodes it");
    assert_eq!(
        older,
        PreD3SessionEvent::PreventedHalts(PreD3Publication {
            count: 3,
            timestamp: 7
        })
    );
    // The WebUI's reader takes `type` and `count` and nothing else.
    assert_eq!(written["type"], "prevented_halts");
    assert_eq!(written["count"], 3);
}

/// A publication written before the leaves (no `leaves` key) still decodes:
/// the count is kept and the leaves are empty.
#[test]
fn a_publication_written_without_leaves_still_decodes() {
    let older = json!({ "type": "prevented_halts", "count": 4, "timestamp": 9 });
    let decoded: SessionEvent = serde_json::from_value(older).expect("decodes");
    let written = serde_json::to_value(&decoded).expect("encodes");
    assert_eq!(written["count"], 4);
    assert_eq!(written["timestamp"], 9);
    assert_eq!(written["leaves"], json!([]), "no leaves: {written}");
}

/// The SSZ layout of the publication with its leaves, and the round trip.
#[test]
fn the_publication_with_leaves_has_pinned_ssz_bytes() {
    let selector = SessionEvent::PreventedHalts(Default::default()).as_ssz_bytes()[0];
    let mut expected = vec![selector];
    // `SessionPreventedHaltsEvent { count: u64, leaves: List, timestamp: u64 }`:
    // fixed part = count, the offset of `leaves` (20 = 8 + 4 + 8), timestamp.
    expected.extend(3u64.to_le_bytes());
    expected.extend(20u32.to_le_bytes());
    expected.extend(7u64.to_le_bytes());
    // `leaves`: a list of variable-size containers, so one offset per element
    // (relative to the list's start), then the elements.
    // `PreventedHaltLeafCount { leaf: List[u8], count: u64 }`: fixed part =
    // the offset of `leaf` (12 = 4 + 8) and the count, then the key's bytes.
    let first = 12 + b"proxy.overload".len() as u32;
    expected.extend(8u32.to_le_bytes());
    expected.extend((8 + first).to_le_bytes());
    expected.extend(12u32.to_le_bytes());
    expected.extend(2u64.to_le_bytes());
    expected.extend(b"proxy.overload");
    expected.extend(12u32.to_le_bytes());
    expected.extend(1u64.to_le_bytes());
    expected.extend(b"safety.prompt");

    let event = publication();
    assert_eq!(event.as_ssz_bytes(), expected, "PreventedHalts with leaves");
    let back = SessionEvent::from_ssz_bytes(&expected).expect("the pinned bytes decode");
    assert_eq!(back, event);
    assert_eq!(
        serde_json::to_value(&back).expect("encodes"),
        serde_json::to_value(&event).expect("encodes"),
        "the round trip keeps the leaves"
    );
}
