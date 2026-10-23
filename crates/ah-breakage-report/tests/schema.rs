// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The closed v1 schema (`specs/Breakage-Ingestion-API.md` § Report contract
//! v1, § Allow-list validation steps 1-3), milestone BI1.
//!
//! # Mocks
//!
//! None. The tests call the real validator on invented report bytes.

mod common;

use ah_breakage_report::{
    MAX_REPORT_BYTES, Rejection, RejectionReason, validate_report, validate_report_at,
};
use common::{
    SPEC_EXAMPLE_COMPACT, SPEC_EXAMPLE_PRETTY, TestLog, example_now, example_value, occurrences_of,
    validate_value,
};
use serde_json::{Value, json};

/// An unknown member's name: client data that a refusal must never echo.
const UNKNOWN_MEMBER: &str = "zz_invented_member_q7";
const UNKNOWN_VALUE: &str = "invented-value-marker";

fn refusal(value: &Value) -> Rejection {
    validate_value(value).expect_err("the report must be refused")
}

fn assert_no_echo(log: &mut TestLog, label: &str, rejection: &Rejection) {
    let rendered = format!("{rejection} {rejection:?}");
    let echoes =
        occurrences_of(&rendered, UNKNOWN_MEMBER) + occurrences_of(&rendered, UNKNOWN_VALUE);
    log.line(format!(
        "{label}: reason={} pointer={:?} echoes={echoes}",
        rejection.reason(),
        rejection.pointer()
    ));
    assert_eq!(
        echoes,
        0,
        "{label}: the refusal echoes client data; see {}",
        log.location()
    );
}

#[test]
fn test_bi1_report_v1_round_trips_and_refuses_unknown_fields() {
    let mut log = TestLog::create("test_bi1_report_v1_round_trips_and_refuses_unknown_fields");

    // The spec's example validates and re-serializes to its canonical form,
    // which itself round-trips byte-identically.
    let validated = validate_report_at(SPEC_EXAMPLE_PRETTY.as_bytes(), example_now())
        .unwrap_or_else(|rejection| panic!("the spec example validates: {rejection}"));
    let canonical = validated.to_json_bytes().expect("serializes");
    assert_eq!(String::from_utf8_lossy(&canonical), SPEC_EXAMPLE_COMPACT);
    let again = validate_report_at(SPEC_EXAMPLE_COMPACT.as_bytes(), example_now())
        .expect("the canonical form validates");
    assert_eq!(
        again.to_json_bytes().expect("serializes"),
        SPEC_EXAMPLE_COMPACT.as_bytes()
    );
    assert_eq!(again, validated);
    assert_eq!(validated.window_start_unix() % 3600, 0);
    // Serializing the ValidatedReport itself gives the same bytes.
    assert_eq!(
        serde_json::to_vec(&validated).expect("serializes"),
        canonical
    );

    // An unknown member at each level is refused as unknown_field with the
    // pointer of the enclosing object, never of the member.
    // (label, mutation, expected pointer)
    type Case = (&'static str, fn(&mut Value), &'static str);
    let cases: [Case; 3] = [
        (
            "top level",
            |v| v[UNKNOWN_MEMBER] = json!(UNKNOWN_VALUE),
            "",
        ),
        (
            "client",
            |v| v["client"][UNKNOWN_MEMBER] = json!(UNKNOWN_VALUE),
            "/client",
        ),
        (
            "changed field",
            |v| v["changed_fields"][1][UNKNOWN_MEMBER] = json!(UNKNOWN_VALUE),
            "/changed_fields/1",
        ),
    ];
    for (label, mutate, pointer) in cases {
        let mut value = example_value();
        mutate(&mut value);
        let rejection = refusal(&value);
        assert_eq!(rejection.reason(), RejectionReason::UnknownField, "{label}");
        assert_eq!(rejection.pointer(), pointer, "{label}");
        assert_no_echo(&mut log, label, &rejection);
    }
}

#[test]
fn test_bi1_parse_failures_map_to_reason_codes_without_messages() {
    let mut log = TestLog::create("test_bi1_parse_failures_map_to_reason_codes_without_messages");
    let cases: Vec<(&str, Value, RejectionReason, &str)> = vec![
        (
            "missing top-level member",
            {
                let mut v = example_value();
                v.as_object_mut().expect("object").remove("occurrences");
                v
            },
            RejectionReason::MissingField,
            "/occurrences",
        ),
        (
            "missing client member",
            {
                let mut v = example_value();
                v["client"].as_object_mut().expect("object").remove("os_family");
                v
            },
            RejectionReason::MissingField,
            "/client/os_family",
        ),
        (
            "string where an integer belongs",
            {
                let mut v = example_value();
                v["occurrences"] = json!(UNKNOWN_VALUE);
                v
            },
            RejectionReason::InvalidType,
            "/occurrences",
        ),
        (
            "float occurrences",
            {
                let mut v = example_value();
                v["occurrences"] = json!(10.0);
                v
            },
            RejectionReason::InvalidType,
            "/occurrences",
        ),
        (
            "null required member",
            {
                let mut v = example_value();
                v["variant"] = Value::Null;
                v
            },
            RejectionReason::InvalidType,
            "/variant",
        ),
        (
            "null optional member",
            {
                let mut v = example_value();
                v["client"]["component_version"] = Value::Null;
                v
            },
            RejectionReason::InvalidType,
            "/client/component_version",
        ),
        (
            "changed field that is not an object",
            {
                let mut v = example_value();
                v["changed_fields"][0] = json!(UNKNOWN_VALUE);
                v
            },
            RejectionReason::InvalidType,
            "/changed_fields/0",
        ),
        (
            "report that is not an object",
            json!([UNKNOWN_VALUE]),
            RejectionReason::InvalidType,
            "",
        ),
        (
            "unknown error class",
            {
                let mut v = example_value();
                v["error_class"] = json!(UNKNOWN_VALUE);
                v
            },
            RejectionReason::InvalidEnumValue,
            "/error_class",
        ),
        (
            "unknown observed value",
            {
                let mut v = example_value();
                v["changed_fields"][1]["observed"] = json!(UNKNOWN_VALUE);
                v
            },
            RejectionReason::InvalidEnumValue,
            "/changed_fields/1/observed",
        ),
        (
            "unknown component",
            {
                let mut v = example_value();
                v["client"]["component"] = json!(UNKNOWN_VALUE);
                v
            },
            RejectionReason::InvalidEnumValue,
            "/client/component",
        ),
        (
            "schema version 2 with a member v1 does not know",
            {
                let mut v = example_value();
                v["schema_version"] = json!(2);
                v[UNKNOWN_MEMBER] = json!(UNKNOWN_VALUE);
                v
            },
            RejectionReason::SchemaVersionUnsupported,
            "/schema_version",
        ),
        (
            "schema version 0",
            {
                let mut v = example_value();
                v["schema_version"] = json!(0);
                v
            },
            RejectionReason::SchemaVersionUnsupported,
            "/schema_version",
        ),
    ];
    for (label, value, reason, pointer) in cases {
        let rejection = refusal(&value);
        assert_eq!(rejection.reason(), reason, "{label}");
        assert_eq!(rejection.pointer(), pointer, "{label}");
        assert_no_echo(&mut log, label, &rejection);
    }

    // Bytes that are not one strict JSON document.
    let repeated = format!(
        r#"{{"schema_version":1,"schema_version":1,"{UNKNOWN_MEMBER}":"{UNKNOWN_VALUE}"}}"#
    );
    let raw_cases: Vec<(&str, Vec<u8>)> = vec![
        ("repeated member", repeated.into_bytes()),
        (
            "trailing bytes",
            format!("{SPEC_EXAMPLE_COMPACT} {UNKNOWN_VALUE}").into_bytes(),
        ),
        ("not UTF-8", b"{\"subsystem\":\"\xff\xfe\"}".to_vec()),
        (
            "not JSON",
            format!("<html>{UNKNOWN_VALUE}</html>").into_bytes(),
        ),
        ("empty", Vec::new()),
    ];
    for (label, bytes) in raw_cases {
        let rejection = validate_report_at(&bytes, example_now()).expect_err(label);
        assert_eq!(
            rejection.reason(),
            RejectionReason::MalformedJson,
            "{label}"
        );
        assert_eq!(rejection.pointer(), "", "{label}");
        assert_no_echo(&mut log, label, &rejection);
    }

    // Size is checked before parsing.
    let mut oversized = SPEC_EXAMPLE_COMPACT.as_bytes().to_vec();
    oversized.resize(MAX_REPORT_BYTES + 1, b' ');
    let rejection = validate_report_at(&oversized, example_now()).expect_err("oversized");
    assert_eq!(rejection.reason(), RejectionReason::BodyTooLarge);
    // Exactly the limit, padded with JSON whitespace, is still parsed.
    let mut at_limit = SPEC_EXAMPLE_COMPACT.as_bytes().to_vec();
    at_limit.resize(MAX_REPORT_BYTES, b' ');
    assert!(validate_report_at(&at_limit, example_now()).is_ok());
}

#[test]
fn test_bi1_field_rules_registry_and_consistency() {
    let mut log = TestLog::create("test_bi1_field_rules_registry_and_consistency");
    type Mutation = fn(&mut Value);
    let cases: Vec<(&str, Mutation, RejectionReason, &str)> = vec![
        (
            "subsystem too long",
            |v| v["subsystem"] = json!("a".repeat(33)),
            RejectionReason::FieldTooLong,
            "/subsystem",
        ),
        (
            "subsystem charset",
            |v| v["subsystem"] = json!("Account-Limits"),
            RejectionReason::InvalidCharset,
            "/subsystem",
        ),
        (
            "too many changed fields",
            |v| {
                let fields: Vec<Value> = (0..17)
                .map(|i| json!({ "path": format!("member_{}", char::from(b'a' + i)), "expected": "number", "observed": "string" }))
                .collect();
                v["changed_fields"] = Value::Array(fields);
            },
            RejectionReason::TooManyItems,
            "/changed_fields",
        ),
        (
            "unsorted changed fields",
            |v| {
                let fields = v["changed_fields"].as_array_mut().expect("array");
                fields.swap(0, 1);
            },
            RejectionReason::UnsortedOrDuplicateFields,
            "/changed_fields",
        ),
        (
            "duplicate changed field path",
            |v| {
                v["changed_fields"][1]["path"] = json!("five_hour.utilization");
            },
            RejectionReason::UnsortedOrDuplicateFields,
            "/changed_fields",
        ),
        (
            "path with an index",
            |v| v["changed_fields"][1]["path"] = json!("limits[0].resets_at"),
            RejectionReason::InvalidFieldPath,
            "/changed_fields/1/path",
        ),
        (
            "path too long",
            |v| v["changed_fields"][1]["path"] = json!("member.".repeat(23) + "x"),
            RejectionReason::FieldTooLong,
            "/changed_fields/1/path",
        ),
        (
            "pre-release outside the grammar",
            |v| v["client"]["app_version"] = json!("0.7.3-nightly"),
            RejectionReason::InvalidCharset,
            "/client/app_version",
        ),
        (
            "window not on the hour",
            |v| v["window_start"] = json!("2026-10-23T14:30:00Z"),
            RejectionReason::InvalidCharset,
            "/window_start",
        ),
        (
            "unregistered subsystem",
            |v| v["subsystem"] = json!("invented-subsystem"),
            RejectionReason::UnregisteredSubsystem,
            "/subsystem",
        ),
        (
            "unregistered provider",
            |v| v["provider"] = json!("google-api"),
            RejectionReason::UnregisteredProvider,
            "/provider",
        ),
        (
            "unregistered collection path",
            |v| v["collection_path"] = json!("legacy_accounts_toml"),
            RejectionReason::UnregisteredCollectionPath,
            "/collection_path",
        ),
        (
            "surface of another provider",
            |v| v["provider"] = json!("openai-chatgpt"),
            RejectionReason::UnregisteredSurface,
            "/surface",
        ),
        (
            "surface on another collection path",
            |v| v["collection_path"] = json!("browser_page"),
            RejectionReason::UnregisteredSurface,
            "/surface",
        ),
        (
            "unregistered variant",
            |v| v["variant"] = json!("v9"),
            RejectionReason::UnregisteredVariant,
            "/variant",
        ),
        (
            "self-test subsystem in a production build",
            |v| {
                v["subsystem"] = json!("breakage-selftest");
                v["provider"] = json!("selftest-provider");
                v["collection_path"] = json!("selftest_api");
                v["surface"] = json!("selftest.alpha");
                v["variant"] = json!("v1");
            },
            if cfg!(feature = "test-registry") {
                RejectionReason::TimestampOutOfRange
            } else {
                RejectionReason::UnregisteredSubsystem
            },
            if cfg!(feature = "test-registry") {
                "/window_start"
            } else {
                "/subsystem"
            },
        ),
        (
            "field class without changed fields",
            |v| v["changed_fields"] = json!([]),
            RejectionReason::InconsistentReport,
            "/changed_fields",
        ),
        (
            "whole-response class with changed fields",
            |v| v["error_class"] = json!("http_404"),
            RejectionReason::InconsistentReport,
            "/changed_fields",
        ),
        (
            "component version off agent_output",
            |v| v["client"]["component_version"] = json!("2.1.0"),
            RejectionReason::InconsistentReport,
            "/client/component_version",
        ),
        (
            "window too far ahead",
            |v| v["window_start"] = json!("2026-10-23T16:00:00Z"),
            RejectionReason::TimestampOutOfRange,
            "/window_start",
        ),
        (
            "window too far behind",
            |v| v["window_start"] = json!("2026-10-16T13:00:00Z"),
            RejectionReason::TimestampOutOfRange,
            "/window_start",
        ),
    ];
    for (label, mutate, reason, pointer) in cases {
        let mut value = example_value();
        if label.starts_with("self-test") && cfg!(feature = "test-registry") {
            // With the self-test subsystem registered the tuple is accepted,
            // so push the window out of range to prove the report got past
            // the registry step.
            value["window_start"] = json!("2026-10-01T00:00:00Z");
        }
        mutate(&mut value);
        let rejection = refusal(&value);
        log.line(format!("{label}: {rejection}"));
        assert_eq!(
            rejection.reason(),
            reason,
            "{label}; see {}",
            log.location()
        );
        assert_eq!(rejection.pointer(), pointer, "{label}");
    }

    // The window boundaries are inclusive: one hour ahead and seven days
    // behind still validate.
    for window in ["2026-10-23T15:00:00Z", "2026-10-16T14:00:00Z"] {
        let mut value = example_value();
        value["window_start"] = json!(window);
        let now = common::example_now() - 1800;
        let result = validate_report_at(&common::bytes_of(&value), now);
        assert!(result.is_ok(), "{window}: {result:?}");
    }

    // A whole-response class with no changed fields is consistent. (The
    // agent_output-only rules cannot be reached here while no agent_output
    // surface is registered; `validate::tests` covers them.)
    let mut value = example_value();
    value["error_class"] = json!("http_404");
    value["changed_fields"] = json!([]);
    assert!(validate_value(&value).is_ok());

    // The system-clock entry point runs the same rules: the example's 2026
    // window is refused or accepted only on the timestamp rule.
    match validate_report(SPEC_EXAMPLE_COMPACT.as_bytes()) {
        Ok(_) => {}
        Err(rejection) => assert_eq!(rejection.reason(), RejectionReason::TimestampOutOfRange),
    }
}
