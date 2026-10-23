// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shape fingerprint and the group key are canonical
//! (`specs/Breakage-Ingestion-API.md` § Grouping and aggregation), milestone
//! BI1b.
//!
//! The golden vectors were computed independently of this crate, with the
//! system `shasum -a 256` over the byte strings the spec defines:
//!
//! ```text
//! printf 'ahbr-shape-v1\n' | shasum -a 256 | cut -c1-32
//! printf 'ahbr-shape-v1\nfive_hour.utilization\tnumber\tstring\nlimits[].resets_at\tstring\tmissing\n' \
//!   | shasum -a 256 | cut -c1-32
//! printf 'account-limits\nanthropic\nprovider_api\nanthropic.oauth_usage\nunknown\ntype_mismatch\n%s\n' \
//!   <example fingerprint> | shasum -a 256
//! printf 'account-limits\nanthropic\nprovider_api\nanthropic.oauth_usage\nv1\nhttp_404\n%s\n' \
//!   <empty fingerprint> | shasum -a 256
//! ```
//!
//! They are the server's grouping contract: changing one regroups every
//! breakage, so a failure here is a breaking change, not a test to update.
//!
//! # Mocks
//!
//! None.

mod common;

use std::cell::Cell;

use ah_breakage_report::fingerprint::to_hex;
use ah_breakage_report::{
    BreakageEvent, ChangedField, Clock, Component, ErrorClass, Expected, FieldPath,
    HourlyAggregator, Observed, OsFamily, ReportingClient, SHAPE_FINGERPRINT_HEX_LEN,
    event_group_key, event_shape_fingerprint, group_key, parse_window_start, shape_fingerprint,
};
use common::{TestLog, example_value, validate_value};
use serde_json::json;

const EXAMPLE_FINGERPRINT: &str = "43f5cd0e8ed0b58a6379379381184972";
const EXAMPLE_GROUP_KEY: &str = "1fa60f929655cd46d986ea46bfb9b21a1fb72e8fff744d13366a4d3e778b3a2b";
const EMPTY_FINGERPRINT: &str = "e4b7cf5404ae65f74f960034ac7d800c";
const EMPTY_V1_HTTP_404_GROUP_KEY: &str =
    "31c55870800c24ac18dd9a154076003241f1382b21e50db81da1fc258c08b1b3";

struct ManualClock(Cell<i64>);

impl Clock for ManualClock {
    fn now_unix(&self) -> i64 {
        self.0.get()
    }
}

/// The spec example as a built event, with its fields added in reverse order.
fn example_event() -> BreakageEvent {
    BreakageEvent::builder(
        "account-limits",
        "anthropic",
        "provider_api",
        "anthropic.oauth_usage",
    )
    .error_class(ErrorClass::TypeMismatch)
    .changed_field(
        ChangedField::expected(
            FieldPath::root().push_key("limits").push_array().push_key("resets_at"),
            Expected::String,
        )
        .observed(Observed::Missing),
    )
    .changed_field(
        ChangedField::expected(
            FieldPath::root().push_key("five_hour").push_key("utilization"),
            Expected::Number,
        )
        .observed(Observed::String),
    )
    .build()
    .expect("the spec example builds")
}

#[test]
fn test_bi1b_shape_fingerprint_and_group_key_are_canonical() {
    let mut log = TestLog::create("test_bi1b_shape_fingerprint_and_group_key_are_canonical");

    // Pinned vectors: the spec example.
    let example = validate_value(&example_value()).expect("the spec example validates");
    let fingerprint = shape_fingerprint(&example);
    log.line(format!("example fingerprint {fingerprint}"));
    assert_eq!(fingerprint, EXAMPLE_FINGERPRINT);
    assert_eq!(fingerprint.len(), SHAPE_FINGERPRINT_HEX_LEN);
    assert!(fingerprint.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(to_hex(&group_key(&example)), EXAMPLE_GROUP_KEY);

    // Pinned vectors: the empty list.
    let mut empty = example_value();
    empty["variant"] = json!("v1");
    empty["error_class"] = json!("http_404");
    empty["changed_fields"] = json!([]);
    let empty = validate_value(&empty).expect("an empty-list report validates");
    assert_eq!(shape_fingerprint(&empty), EMPTY_FINGERPRINT);
    assert_eq!(to_hex(&group_key(&empty)), EMPTY_V1_HTTP_404_GROUP_KEY);

    // Not on client fields, window_start or occurrences.
    let mut other_envelope = example_value();
    other_envelope["client"] = json!({
        "app_version": "1.0.0-rc.2", "component": "proxy", "os_family": "windows"
    });
    other_envelope["window_start"] = json!("2026-10-23T13:00:00Z");
    other_envelope["occurrences"] = json!(1000);
    let other_envelope = validate_value(&other_envelope).expect("validates");
    assert_eq!(shape_fingerprint(&other_envelope), EXAMPLE_FINGERPRINT);
    assert_eq!(to_hex(&group_key(&other_envelope)), EXAMPLE_GROUP_KEY);

    // On every changed-field component, and on every group tuple field.
    let mut variants = Vec::new();
    for (pointer, value) in [
        ("/changed_fields/0/path", json!("five_hour.used")),
        ("/changed_fields/0/expected", json!("string")),
        ("/changed_fields/1/observed", json!("null")),
    ] {
        let mut changed = example_value();
        *changed.pointer_mut(pointer).expect("pointer exists") = value;
        let changed = validate_value(&changed).expect("validates");
        assert_ne!(
            shape_fingerprint(&changed),
            EXAMPLE_FINGERPRINT,
            "{pointer}"
        );
        variants.push(to_hex(&group_key(&changed)));
    }
    let mut dropped = example_value();
    dropped["changed_fields"].as_array_mut().expect("array").pop();
    let dropped = validate_value(&dropped).expect("validates");
    assert_ne!(shape_fingerprint(&dropped), EXAMPLE_FINGERPRINT);
    for (member, value) in [
        ("variant", json!("v1")),
        ("error_class", json!("missing_field")),
        ("collection_path", json!("proxy_body")),
    ] {
        let mut changed = example_value();
        changed[member] = value;
        let changed = validate_value(&changed).expect("validates");
        assert_eq!(shape_fingerprint(&changed), EXAMPLE_FINGERPRINT, "{member}");
        variants.push(to_hex(&group_key(&changed)));
    }
    variants.push(EXAMPLE_GROUP_KEY.to_string());
    let before = variants.len();
    variants.sort();
    variants.dedup();
    assert_eq!(
        variants.len(),
        before,
        "every change gives a distinct group key"
    );

    // The client computes the same values from the event, whatever order the
    // parser added its fields in, and the aggregated report agrees.
    let event = example_event();
    assert_eq!(event_shape_fingerprint(&event), EXAMPLE_FINGERPRINT);
    assert_eq!(to_hex(&event_group_key(&event)), EXAMPLE_GROUP_KEY);
    let hour = parse_window_start("2026-10-23T14:00:00Z").expect("parses");
    let clock = ManualClock(Cell::new(hour + 60));
    let mut aggregator = HourlyAggregator::new(&clock);
    let client = ReportingClient::new("0.7.3", Component::Daemon, OsFamily::Linux).expect("valid");
    for _ in 0..10 {
        aggregator.record(&event, &client);
    }
    clock.0.set(hour + 3600);
    aggregator.close_elapsed();
    let report = aggregator.pop_unsent().expect("one report");
    assert_eq!(
        report.to_json_bytes().expect("serializes"),
        example.to_json_bytes().expect("serializes"),
        "the aggregated event is the spec example, byte for byte"
    );
    assert_eq!(shape_fingerprint(&report), EXAMPLE_FINGERPRINT);
    assert_eq!(group_key(&report), event_group_key(&event));
}
