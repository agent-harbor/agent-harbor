// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA2: the published protocol schema and its golden documents.
//!
//! `specs/Schemas/project-materializer.v1.schema.json` is the contract; the
//! golden documents beside it (`project-materializer.v1.golden/`) are one
//! request and one response per operation, plus error responses. Each golden
//! must validate against exactly its own definition, round-trip through the
//! Rust protocol types unchanged, and an unknown protocol version must be
//! refused with a typed error on both sides of the seam.
//!
//! Mocks: `PanickingAdapter` stands in for a materializer implementation in
//! the adapter-side version check. It is not a stub of a boundary: the code
//! under test is the shared envelope handling (`adapter::handle`), which must
//! refuse the request *before* any implementation method is reached — the
//! adapter panics if it is. The real-process version refusal of a real
//! adapter is the conformance suite's `unknown-protocol-version-refused` check.

use ah_project_materializer::adapter::{ProjectMaterializerAdapter, handle};
use ah_project_materializer::canonical::snapshot_id_matches;
use ah_project_materializer::client::{RawOutput, interpret, parse_response};
use ah_project_materializer::protocol::*;
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::schema::{Definition, Direction, validate};
use ah_project_materializer::{ProjectMaterializerClient, ProjectMaterializerError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::PathBuf;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Schemas/project-materializer.v1.golden")
}

fn golden(name: &str) -> Value {
    let path = golden_dir().join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Each golden file and the definition it instantiates.
fn goldens() -> Vec<(&'static str, Definition)> {
    let mut all = Vec::new();
    for op in Operation::ALL {
        let request: &'static str = Box::leak(format!("{op}.request.json").into_boxed_str());
        let response: &'static str = Box::leak(format!("{op}.response.json").into_boxed_str());
        all.push((request, Definition::Message(op, Direction::Request)));
        all.push((response, Definition::Message(op, Direction::Response)));
    }
    all.push(("plan.error.response.json", Definition::ErrorResponse));
    all.push((
        "unsupported-version.error.response.json",
        Definition::ErrorResponse,
    ));
    all
}

/// Deserialize `value` as `T` and serialize it back: the result must be the
/// same document (no field the types drop, none they invent).
fn round_trips<T: DeserializeOwned + Serialize>(name: &str, value: &Value) {
    let typed: T = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
    let back = serde_json::to_value(&typed).expect("serialize");
    assert_eq!(
        &back, value,
        "{name} does not round-trip through the protocol types"
    );
}

struct PanickingAdapter;

impl ProjectMaterializerAdapter for PanickingAdapter {
    fn describe(&self, _: &Value, _: DescribeParams) -> Result<DescribeResult, ProtocolError> {
        panic!("a refused request reached the implementation")
    }
    fn resolve(&self, _: &Value, _: ResolveParams) -> Result<ResolveResult, ProtocolError> {
        panic!("a refused request reached the implementation")
    }
    fn plan(&self, _: &Value, _: PlanParams) -> Result<Plan, ProtocolError> {
        panic!("a refused request reached the implementation")
    }
    fn materialize(
        &self,
        _: &Value,
        _: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError> {
        panic!("a refused request reached the implementation")
    }
}

fn raw(document: &Value, code: i32) -> RawOutput {
    RawOutput {
        code: Some(code),
        status: format!("exit status: {code}"),
        stdout: serde_json::to_vec(document).expect("serialize"),
        stderr: Vec::new(),
        isolation: None,
    }
}

/// Golden request/response documents for every operation validate against the
/// published schema — each against its own definition only — and round-trip
/// through the protocol types; an unknown protocol version is refused with a
/// typed error by the adapter side and by the client side.
/// @tag wa2
/// @tag materializer
#[test]
fn test_materializer_schema_golden_v1() {
    // Vacuity guard: a golden exists for every definition the schema has.
    let goldens = goldens();
    let covered: std::collections::BTreeSet<String> =
        goldens.iter().map(|(_, definition)| definition.name()).collect();
    for definition in Definition::all() {
        assert!(
            covered.contains(&definition.name()),
            "no golden for {}",
            definition.name()
        );
    }
    let on_disk = std::fs::read_dir(golden_dir()).expect("golden dir").count();
    assert_eq!(on_disk, goldens.len(), "every golden file is listed here");

    for (name, definition) in &goldens {
        let document = golden(name);
        // Its own definition accepts it.
        if let Err(errors) = validate(*definition, &document) {
            panic!("{name} violates {}: {errors:?}", definition.name());
        }
        // No other definition does: the schema discriminates.
        for other in Definition::all() {
            if other != *definition {
                assert!(
                    validate(other, &document).is_err(),
                    "{name} also validates against {}",
                    other.name()
                );
            }
        }
        // Negative controls: an unknown field, and a missing required one.
        let mut extra = document.clone();
        extra["unexpected"] = Value::Bool(true);
        assert!(
            validate(*definition, &extra).is_err(),
            "{name} + an unknown field validates"
        );
        let mut missing = document.clone();
        missing.as_object_mut().expect("object").remove("protocol_version");
        assert!(
            validate(*definition, &missing).is_err(),
            "{name} without protocol_version validates"
        );
    }

    // The types mirror the schema exactly.
    round_trips::<Request<DescribeParams>>("describe.request", &golden("describe.request.json"));
    round_trips::<Response<DescribeResult>>("describe.response", &golden("describe.response.json"));
    round_trips::<Request<ResolveParams>>("resolve.request", &golden("resolve.request.json"));
    round_trips::<Response<ResolveResult>>("resolve.response", &golden("resolve.response.json"));
    round_trips::<Request<PlanParams>>("plan.request", &golden("plan.request.json"));
    round_trips::<Response<Plan>>("plan.response", &golden("plan.response.json"));
    round_trips::<Request<MaterializeParams>>(
        "materialize.request",
        &golden("materialize.request.json"),
    );
    round_trips::<Response<MaterializeResult>>(
        "materialize.response",
        &golden("materialize.response.json"),
    );
    round_trips::<Response<Value>>("plan.error", &golden("plan.error.response.json"));

    // The golden snapshot is content-addressed, and a changed byte breaks it.
    let resolved: Response<ResolveResult> =
        serde_json::from_value(golden("resolve.response.json")).expect("typed");
    let mut snapshot = resolved.result.expect("result").snapshot;
    assert!(
        snapshot_id_matches(&snapshot),
        "the golden snapshot id is its content address"
    );
    snapshot.data["pins"]["lib"] = Value::from("3333333333333333333333333333333333333334");
    assert!(
        !snapshot_id_matches(&snapshot),
        "a changed pin changes the address"
    );

    // Every golden response is accepted by the client's checks.
    for op in Operation::ALL {
        let document = golden(&format!("{op}.response.json"));
        parse_response(op, &raw(&document, 0)).unwrap_or_else(|e| panic!("{op}: {e}"));
    }

    // Unknown protocol version, adapter side: refused with the typed code and
    // the versions spoken, before the implementation is reached.
    for op in Operation::ALL {
        let mut request = golden(&format!("{op}.request.json"));
        request["protocol_version"] = Value::from(2);
        let (response, ok) = handle(&PanickingAdapter, &request.to_string());
        assert!(!ok, "{op}: a version-2 request is a failure");
        validate(Definition::ErrorResponse, &response)
            .unwrap_or_else(|e| panic!("{op}: the refusal violates the schema: {e:?}"));
        assert_eq!(
            response["error"]["code"], "unsupported-protocol-version",
            "{op}"
        );
        assert_eq!(
            response["error"]["supported_versions"],
            serde_json::json!([1]),
            "{op}"
        );
        assert_eq!(
            response["operation"],
            op.as_str(),
            "{op}: the refusal names the operation"
        );
    }
    // ... and the client surfaces that refusal as the typed error.
    let refusal = golden("unsupported-version.error.response.json");
    match interpret::<Value>(Operation::Describe, &raw(&refusal, 1)) {
        Err(ProjectMaterializerError::UnsupportedProtocolVersion { supported, .. }) => {
            assert_eq!(supported, vec![1]);
        }
        other => panic!("the refusal was not surfaced as the typed error: {other:?}"),
    }
    // Control: another refusal is a plain refusal with its code.
    match interpret::<Value>(
        Operation::Plan,
        &raw(&golden("plan.error.response.json"), 1),
    ) {
        Err(ProjectMaterializerError::Refused { error, .. }) => {
            assert_eq!(error.code, ErrorCode::UnknownProject);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // Unknown protocol version, client side: a response in another version.
    let mut newer = golden("plan.response.json");
    newer["protocol_version"] = Value::from(2);
    match parse_response(Operation::Plan, &raw(&newer, 0)) {
        Err(ProjectMaterializerError::UnsupportedProtocolVersion { found, .. }) => {
            assert_eq!(found, "2")
        }
        other => panic!("a version-2 response was not refused: {other:?}"),
    }
    // ... and a descriptor declaring another version is refused before any
    // process runs (the program exists; only the version is wrong).
    let program = std::env::current_exe().expect("current exe").display().to_string();
    let descriptor = |version| ProjectMaterializerDescriptor {
        id: "golden".to_string(),
        argv: vec![program.clone()],
        protocol_version: version,
        config: None,
        required_capabilities: Vec::new(),
        origin: DescriptorOrigin::Builtin,
    };
    assert!(matches!(
        ProjectMaterializerClient::new(descriptor(2)),
        Err(ProjectMaterializerError::UnsupportedProtocolVersion { .. })
    ));
    assert!(
        ProjectMaterializerClient::new(descriptor(1)).is_ok(),
        "control: version 1 is accepted"
    );
}
