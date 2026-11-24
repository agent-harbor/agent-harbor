// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2: the cache backend wire form and its golden documents.
//!
//! `specs/Schemas/cache-backend.v1.schema.json` is the contract; the golden
//! documents beside it (`cache-backend.v1.golden/`) are one request and one
//! response per operation plus error responses. Each golden must validate
//! against exactly its own definition and round-trip through the Rust
//! protocol types unchanged; a payload in an older or newer protocol version,
//! or naming an operation version 1 does not define, must be refused with a
//! diagnostic naming the version, on the backend side and on the Agent
//! Harbor side of the seam.
//!
//! No mocks: the backend side is the real composable reference backend over a
//! temporary store, driven through the same envelope handling a backend
//! process uses (`adapter::handle`).

use ah_cache_algebra::adapter::handle;
use ah_cache_algebra::client::interpret;
use ah_cache_algebra::protocol::*;
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use ah_cache_algebra::schema::{Definition, Direction, validate};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::PathBuf;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/Schemas/cache-backend.v1.golden")
}

fn golden(name: &str) -> Value {
    let path = golden_dir().join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Each golden file and the definition it instantiates.
fn goldens() -> Vec<(String, Definition)> {
    let mut all = Vec::new();
    for op in Operation::ALL {
        all.push((
            format!("{op}.request.json"),
            Definition::Message(op, Direction::Request),
        ));
        all.push((
            format!("{op}.response.json"),
            Definition::Message(op, Direction::Response),
        ));
    }
    all.push((
        "contract.rebuild.response.json".to_string(),
        Definition::Message(Operation::Contract, Direction::Response),
    ));
    // Schema revision 2 (NSP6): a contract that cuts a repository to paths.
    all.push((
        "contract.paths.request.json".to_string(),
        Definition::Message(Operation::Contract, Direction::Request),
    ));
    // Schema revision 3 (NSP7): an export that writes a delivery bundle.
    all.push((
        "export.delivery.request.json".to_string(),
        Definition::Message(Operation::Export, Direction::Request),
    ));
    for error in [
        "export.delivery-unsupported",
        "combine.not-composable",
        "combine.incompatible",
        "unsupported-version",
        "unknown-operation",
    ] {
        all.push((
            format!("{error}.error.response.json"),
            Definition::ErrorResponse,
        ));
    }
    all
}

fn round_trips<T: DeserializeOwned + Serialize>(name: &str) {
    let value = golden(name);
    let typed: T = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
    let back = serde_json::to_value(&typed).expect("serialize");
    assert_eq!(
        back, value,
        "{name} does not round-trip through the protocol types"
    );
}

/// The backend contract's wire form matches its golden files, and a payload
/// with an unknown operation or an older (or newer) protocol version is
/// refused with a diagnostic naming the version.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_backend_wire_form_golden() {
    // Vacuity guard: a golden exists for every definition, and every file
    // in the directory is listed here.
    let goldens = goldens();
    for definition in Definition::all() {
        assert!(
            goldens.iter().any(|(_, d)| *d == definition),
            "no golden for {}",
            definition.name()
        );
    }
    let on_disk = std::fs::read_dir(golden_dir()).expect("golden dir").count();
    assert_eq!(on_disk, goldens.len(), "every golden file is listed here");

    for (name, definition) in &goldens {
        let document = golden(name);
        if let Err(errors) = validate(*definition, &document) {
            panic!("{name} violates {}: {errors:?}", definition.name());
        }
        // No other definition accepts it: the schema discriminates.
        for other in Definition::all() {
            if other != *definition {
                assert!(
                    validate(other, &document).is_err(),
                    "{name} also validates against {}",
                    other.name()
                );
            }
        }
        // Negative controls: an unknown field, a missing version, another
        // version.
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
            "{name} without a version validates"
        );
        let mut older = document.clone();
        older["protocol_version"] = Value::from(0);
        assert!(
            validate(*definition, &older).is_err(),
            "{name} in version 0 validates"
        );
    }

    // The types mirror the schema exactly.
    round_trips::<Request<DescribeParams>>("describe.request.json");
    round_trips::<Response<BackendDescription>>("describe.response.json");
    round_trips::<Request<ProduceParams>>("produce.request.json");
    round_trips::<Response<Artifact>>("produce.response.json");
    round_trips::<Request<CombineParams>>("combine.request.json");
    round_trips::<Response<Artifact>>("combine.response.json");
    round_trips::<Request<CompatibleParams>>("compatible.request.json");
    round_trips::<Response<Compatibility>>("compatible.response.json");
    round_trips::<Request<ContractParams>>("contract.request.json");
    round_trips::<Response<ContractOutcome>>("contract.response.json");
    round_trips::<Response<ContractOutcome>>("contract.rebuild.response.json");
    round_trips::<Request<ExportParams>>("export.request.json");
    round_trips::<Response<ExportResult>>("export.response.json");
    round_trips::<Request<ImportParams>>("import.request.json");
    round_trips::<Response<ImportResult>>("import.response.json");
    round_trips::<Request<ExportParams>>("export.delivery.request.json");
    round_trips::<Request<InspectParams>>("inspect.request.json");
    round_trips::<Response<BundleManifest>>("inspect.response.json");
    for (name, definition) in &goldens {
        if *definition == Definition::ErrorResponse {
            round_trips::<Response<Value>>(name);
        }
    }

    // Every golden response is accepted by the Agent Harbor side's checks,
    // and every golden error surfaces as its typed code.
    let ok = |op: Operation, name: &str| {
        interpret::<Value>(op, &golden(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    };
    for op in Operation::ALL {
        ok(op, &format!("{op}.response.json"));
    }
    ok(Operation::Contract, "contract.rebuild.response.json");
    let refused = |op: Operation, name: &str| -> ProtocolError {
        interpret::<Value>(op, &golden(name)).expect_err(name)
    };
    assert_eq!(
        refused(
            Operation::Combine,
            "combine.not-composable.error.response.json"
        )
        .code,
        ErrorCode::NotComposable
    );
    let incompatible = refused(
        Operation::Combine,
        "combine.incompatible.error.response.json",
    );
    assert_eq!(incompatible.code, ErrorCode::Incompatible);
    assert_eq!(
        incompatible.explanation.expect("explanation")[0].input,
        "configuration.features"
    );
    assert_eq!(
        refused(
            Operation::Describe,
            "unsupported-version.error.response.json"
        )
        .code,
        ErrorCode::UnsupportedProtocolVersion
    );

    // The backend side: a real backend behind the envelope handling.
    let store = tempfile::tempdir().expect("store");
    let backend =
        StoreBackend::composable(store.path(), Box::new(SyntheticBuilder)).expect("backend");

    // Control: a golden request in version 1 is answered.
    let (response, success) = handle(&backend, &golden("describe.request.json").to_string());
    assert!(success, "describe in version 1 is answered: {response}");
    validate(
        Definition::Message(Operation::Describe, Direction::Response),
        &response,
    )
    .expect("the real describe response conforms");
    assert_eq!(response["result"]["mode"], "composable");
    assert_eq!(response["result"]["schema_version"], SCHEMA_VERSION);

    // Older and newer versions, for every operation's golden request.
    for op in Operation::ALL {
        for version in [0u32, 2] {
            let mut request = golden(&format!("{op}.request.json"));
            request["protocol_version"] = Value::from(version);
            let (response, success) = handle(&backend, &request.to_string());
            assert!(!success, "{op} in version {version} is refused");
            validate(Definition::ErrorResponse, &response)
                .unwrap_or_else(|e| panic!("{op}: the refusal violates the schema: {e:?}"));
            let error = &response["error"];
            assert_eq!(
                error["code"], "unsupported-protocol-version",
                "{op} v{version}"
            );
            assert_eq!(error["supported_versions"], serde_json::json!([1]), "{op}");
            let message = error["message"].as_str().expect("message");
            assert!(
                message.contains(&format!("version {version} ")),
                "{op}: the diagnostic names version {version}: {message}"
            );
            assert_eq!(
                response["operation"],
                op.as_str(),
                "the refusal names the operation"
            );
        }
    }

    // An operation version 1 does not define.
    for name in ["merge", "Produce", ""] {
        let request = serde_json::json!({
            "protocol_version": 1, "operation": name, "params": {}
        });
        let (response, success) = handle(&backend, &request.to_string());
        assert!(!success, "{name:?} is refused");
        validate(Definition::ErrorResponse, &response).expect("the refusal conforms");
        assert_eq!(response["error"]["code"], "unknown-operation", "{name:?}");
        let message = response["error"]["message"].as_str().expect("message");
        assert!(
            message.contains(&format!("{name:?}")) && message.contains("protocol version 1"),
            "the diagnostic names the operation and the version: {message}"
        );
    }
    // ... and with no operation at all.
    let (response, _) = handle(&backend, r#"{"protocol_version": 1, "params": {}}"#);
    assert_eq!(response["error"]["code"], "unknown-operation");

    // The Agent Harbor side: a response in another version is refused,
    // naming it, before anything else is read.
    for version in [0u32, 2] {
        let mut response = golden("produce.response.json");
        response["protocol_version"] = Value::from(version);
        let error = interpret::<Artifact>(Operation::Produce, &response).expect_err("refused");
        assert_eq!(error.code, ErrorCode::UnsupportedProtocolVersion);
        assert!(
            error.message.contains(&format!("version {version} ")),
            "{}",
            error.message
        );
    }
    // ... a response for another operation is refused ...
    let error = interpret::<Artifact>(Operation::Combine, &golden("produce.response.json"))
        .expect_err("a produce response to a combine request");
    assert_eq!(error.code, ErrorCode::Internal);
    // ... and a response the schema forbids is refused, naming the operation.
    let mut broken = golden("produce.response.json");
    broken["result"]["identity"] = Value::from("../escape");
    let error = interpret::<Artifact>(Operation::Produce, &broken).expect_err("bad identity");
    assert!(
        error.message.contains("produce response violates"),
        "{}",
        error.message
    );
}
