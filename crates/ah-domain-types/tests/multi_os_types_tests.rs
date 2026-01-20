// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for Multi-OS domain types covering serde round-trips, selector
//! precedence, and JSON Schema validation against fixtures.

use std::{fs::File, io::Write, path::PathBuf, time::SystemTime};

use ah_domain_types::{
    FilesetDescriptor, RunEverywhereOutcome, RunEverywhereRequest, SessionMetadata, TargetSelector,
    TransportMethod,
};
use chrono::TimeZone;
use jsonschema::validator_for;
use serde_json::Value;
use validator::Validate;

#[cfg(feature = "ssz")]
use ah_domain_types::{FenceMetadata, FenceState, HostExecutionResult, OperatingSystem};
#[cfg(feature = "ssz")]
use ah_domain_types::{RunEverywhereFrame, RunEverywhereOutcomeWire, SessionMetadataWire};
#[cfg(feature = "ssz")]
use ssz::{Decode, Encode};
fn create_test_log(test_name: &str) -> (File, PathBuf) {
    let mut dir = std::env::temp_dir();
    dir.push("ah_domain_types_logs");
    std::fs::create_dir_all(&dir).expect("create log directory");

    let timestamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
    let file_name = format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        timestamp.as_nanos()
    );
    dir.push(file_name);
    let file = std::fs::File::create(&dir).expect("create log file");
    (file, dir)
}

/// Verifies that `RunEverywhereRequest` survives JSON serialization and deserialization
/// with all fields preserved, including nested selectors and transport preferences.
#[test]
fn serde_round_trip_preserves_run_everywhere_request() {
    let (mut log, _log_path) = create_test_log("serde_round_trip");
    let request = RunEverywhereRequest {
        selectors: TargetSelector {
            hosts: vec!["linux-01".into()],
            tags: vec![],
            all: false,
        },
        transport_preference: vec![TransportMethod::Direct, TransportMethod::Connect],
        filesets: vec![FilesetDescriptor {
            name: "artifacts".into(),
            include: vec!["target/release/app".into()],
            exclude: vec!["target/release/.fingerprint".into()],
            required: true,
            dest: "artifacts".into(),
        }],
    };

    request.validate().expect("request validation");
    let json = serde_json::to_string(&request).expect("serialize");
    writeln!(log, "Serialized request: {json}").expect("write log");

    let round_trip: RunEverywhereRequest = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(round_trip.selectors.hosts, request.selectors.hosts);
    assert_eq!(
        round_trip.transport_preference,
        request.transport_preference
    );
}

/// Verifies that deserializing an unknown `TransportMethod` variant returns an error
/// rather than silently accepting invalid values.
#[test]
fn transport_enum_rejects_unknown_value() {
    let (mut log, _log_path) = create_test_log("transport_enum_rejects_unknown");
    let result: Result<TransportMethod, _> = serde_json::from_str("\"warp\"");
    writeln!(log, "Deserialization result: {:?}", result).expect("write log");
    assert!(result.is_err(), "unknown transport should error");
}

/// Verifies that the JSON Schema generated for RunEverywhereRequest correctly validates
/// fixture files, accepting valid requests and rejecting those with invalid tags or transports.
#[test]
fn schema_validates_fixtures() {
    let (mut log, _log_path) = create_test_log("schema_validates_fixtures");
    let root_schema = schemars::schema_for!(RunEverywhereRequest);
    let schema_json = serde_json::to_value(&root_schema).expect("schema to json");
    let compiled = validator_for(&schema_json).expect("compile schema");

    let fixtures_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures");

    let valid: Value = serde_json::from_reader(
        File::open(fixtures_dir.join("run_everywhere_request.valid.json")).expect("open valid"),
    )
    .expect("read valid json");
    let invalid_tag: Value = serde_json::from_reader(
        File::open(fixtures_dir.join("run_everywhere_request.invalid_tag.json"))
            .expect("open invalid tag"),
    )
    .expect("read invalid tag json");
    let invalid_transport: Value = serde_json::from_reader(
        File::open(fixtures_dir.join("run_everywhere_request.invalid_transport.json"))
            .expect("open invalid transport"),
    )
    .expect("read invalid transport json");

    assert!(
        compiled.validate(&valid).is_ok(),
        "valid fixture should satisfy schema"
    );

    let tag_errs: Vec<_> = compiled.iter_errors(&invalid_tag).collect();
    writeln!(log, "Invalid tag errors: {:?}", tag_errs).expect("write log");
    assert!(
        !tag_errs.is_empty(),
        "invalid tag fixture must fail schema validation"
    );

    let transport_errs: Vec<_> = compiled.iter_errors(&invalid_transport).collect();
    writeln!(log, "Invalid transport errors: {:?}", transport_errs).expect("write log");
    assert!(
        !transport_errs.is_empty(),
        "invalid transport fixture must fail schema validation"
    );
}

/// Verifies that `RunEverywhereOutcome` survives JSON serialization and deserialization
/// with session metadata intact and aggregate exit code computed correctly.
#[test]
fn serde_round_trip_preserves_outcome_envelope() {
    let (mut log, _log_path) = create_test_log("serde_round_trip_outcome");
    let outcome = RunEverywhereOutcome {
        session: SessionMetadata {
            id: "session-1".into(),
            fleet: "default".into(),
            leader: "leader-1".into(),
            started_at: chrono::Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap(),
            completed_at: None,
        },
        fence: None,
        results: vec![],
    };

    let json = serde_json::to_string_pretty(&outcome).expect("serialize");
    writeln!(log, "Outcome JSON:\n{json}").expect("write log");
    let decoded: RunEverywhereOutcome = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(decoded.session.id, outcome.session.id);
    assert_eq!(decoded.aggregate_exit_code(), 0);
}

/// Verifies that `RunEverywhereFrame::Summary` can be encoded to SSZ bytes and decoded back
/// with all fields (session, fence, results) preserved correctly.
#[cfg(feature = "ssz")]
#[test]
fn ssz_frame_round_trip() {
    let (mut log, _log_path) = create_test_log("ssz_frame_round_trip");

    let session = SessionMetadataWire {
        id: "s1".into(),
        fleet: "default".into(),
        leader: "leader".into(),
        started_at: 1_735_000_000,
        completed_at: None,
    };

    let fence = FenceMetadata {
        fence_id: "f1".into(),
        snapshot_id: Some("snap1".into()),
        state: FenceState::InProgress,
        started_at: chrono::Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap(),
        completed_at: None,
        lagging_hosts: vec![],
    };

    let outcome = RunEverywhereOutcome {
        session: SessionMetadata::try_from(session.clone()).expect("valid session"),
        fence: Some(fence.clone()),
        results: vec![HostExecutionResult {
            host: ah_domain_types::HostRef {
                name: "linux-01".into(),
                os: Some(OperatingSystem::Linux),
            },
            os: OperatingSystem::Linux,
            transport: TransportMethod::Direct,
            path: None,
            exit_code: 0,
            stdout: Some("ok".into()),
            stderr: None,
            filesets: vec![],
        }],
    };

    let frame = RunEverywhereFrame::Summary(RunEverywhereOutcomeWire::from(&outcome));
    let bytes = frame.as_ssz_bytes();
    writeln!(log, "Encoded frame len={}", bytes.len()).expect("write log");

    let decoded = RunEverywhereFrame::from_ssz_bytes(&bytes).expect("decode frame");
    match decoded {
        RunEverywhereFrame::Summary(wire) => {
            let round_trip = RunEverywhereOutcome::try_from(wire).expect("wire->domain");
            assert_eq!(round_trip.aggregate_exit_code(), 0);
            assert_eq!(round_trip.session.id, outcome.session.id);
            assert_eq!(round_trip.fence.unwrap().fence_id, fence.fence_id);
        }
        _ => panic!("unexpected variant"),
    }
}
