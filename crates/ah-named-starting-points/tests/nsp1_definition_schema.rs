// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP1: the starting-point definition schema, its golden documents and its
//! refusals (`specs/Named-Starting-Points.md` § "Definition" → "Schema").
//!
//! `specs/Schemas/starting-point-definition.v1.schema.json` is the published
//! contract and `ah_named_starting_points::definition` the validator the
//! product runs. Each golden definition must validate against the schema,
//! parse, and round-trip through the configuration type unchanged. Each
//! refusal case is one golden with exactly one fault; it must be refused for
//! its own reason, naming its field, by the validator, and (except the
//! registry-dependent unknown materializer) by the schema too.
//!
//! # Mocks
//!
//! None: the documents are parsed by the production validator and the
//! published schema. The set of registered materializers is the one the
//! built-in registry holds (`plain-git`); the registry itself is exercised by
//! the end-to-end tests.

use std::collections::BTreeSet;
use std::path::PathBuf;

use ah_config_types::starting_point_definitions::StartingPointDefinitionBody;
use ah_named_starting_points::{RefusalReason, parse_definition};
use serde_json::{Value, json};

fn spec_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/Schemas")
}

fn schema() -> jsonschema::Validator {
    let path = spec_dir().join("starting-point-definition.v1.schema.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let value: Value = serde_json::from_str(&text).expect("schema is JSON");
    jsonschema::validator_for(&value).expect("schema compiles")
}

/// `(name, document)` of every golden definition.
fn goldens() -> Vec<(String, Value)> {
    let dir = spec_dir().join("starting-point-definition.v1.golden");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("entry").path();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let name = file.split('.').next().unwrap().to_string();
        let text = std::fs::read_to_string(&path).expect("read golden");
        let value: Value = serde_json::from_str(&text).expect("golden is JSON");
        out.push((name, value));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.to_string().cmp(&b.1.to_string())));
    out
}

fn golden(kind: &str) -> Value {
    let path = spec_dir()
        .join("starting-point-definition.v1.golden")
        .join(format!("{kind}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("JSON")
}

fn known() -> BTreeSet<String> {
    BTreeSet::from(["plain-git".to_string()])
}

/// One refusal case: a golden with one fault, and the same with the fault
/// corrected.
struct Case {
    what: &'static str,
    faulty: Value,
    corrected: Value,
    reason: RefusalReason,
    field: &'static str,
    /// Whether the published schema can see the fault (an unregistered
    /// materializer is the registry's to decide).
    schema_refuses: bool,
}

fn cases() -> Vec<Case> {
    let repositories = golden("web.repositories");
    let paths = golden("api.paths");
    let edit = |base: &Value, f: &dyn Fn(&mut Value)| {
        let mut value = base.clone();
        f(&mut value);
        value
    };
    vec![
        Case {
            what: "an unknown materializer",
            faulty: edit(&repositories, &|v| {
                v["materializer"] = json!("no-such-materializer")
            }),
            corrected: edit(&repositories, &|v| v["materializer"] = json!("plain-git")),
            reason: RefusalReason::UnknownMaterializer,
            field: "materializer",
            schema_refuses: false,
        },
        Case {
            what: "two sources",
            faulty: edit(&repositories, &|v| v["source"]["subset"] = json!("web")),
            corrected: edit(&repositories, &|v| {
                v["source"].as_object_mut().unwrap().remove("repositories");
                v["source"]["subset"] = json!("web");
            }),
            reason: RefusalReason::TwoSources,
            field: "source.repositories, source.subset",
            schema_refuses: true,
        },
        Case {
            what: "an empty selection",
            faulty: edit(&repositories, &|v| v["source"]["repositories"] = json!([])),
            corrected: edit(&repositories, &|v| {
                v["source"]["repositories"] = json!(["lib"])
            }),
            reason: RefusalReason::EmptySelection,
            field: "source.repositories",
            schema_refuses: true,
        },
        Case {
            what: "a path prefix outside its repository",
            faulty: edit(&paths, &|v| {
                v["source"]["paths"]["prefixes"] = json!(["services/api", "../other-repo"]);
            }),
            corrected: edit(&paths, &|v| {
                v["source"]["paths"]["prefixes"] = json!(["services/api", "other-dir"]);
            }),
            reason: RefusalReason::PathOutsideRepository,
            field: "source.paths.prefixes",
            schema_refuses: true,
        },
        Case {
            what: "a cache algebra mode that is not composable or whole-workspace",
            faulty: edit(&repositories, &|v| v["cache"]["mode"] = json!("per-file")),
            corrected: edit(&repositories, &|v| {
                v["cache"]["mode"] = json!("whole-workspace")
            }),
            reason: RefusalReason::UnknownCacheMode,
            field: "cache.mode",
            schema_refuses: true,
        },
        // NSP-AREQ11: enforced isolation over a path subset is refused with a
        // reason naming the version-1 limit.
        Case {
            what: "enforced isolation over a path subset",
            faulty: edit(&paths, &|v| {
                v["source"]["paths"]["isolation"] = json!("enforced")
            }),
            corrected: edit(&paths, &|v| {
                v["source"]["paths"]["isolation"] = json!("focus-only")
            }),
            reason: RefusalReason::EnforcedPathIsolation,
            field: "source.paths.isolation",
            schema_refuses: true,
        },
    ]
}

/// The schema accepts the documented definitions and refuses, naming the
/// field, an unknown materializer, two sources, an empty selection, a path
/// prefix outside its repository and an unknown cache algebra mode.
/// @tag nsp1
#[test]
fn test_definition_schema_golden_and_refusals() {
    let validator = schema();
    let goldens = goldens();
    // Vacuity guard: every selection form has a golden.
    let kinds: BTreeSet<&str> = goldens
        .iter()
        .filter_map(|(_, value)| value["source"].as_object())
        .flat_map(|source| source.keys().map(String::as_str))
        .filter(|key| *key != "workspace")
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from(["paths", "repositories", "subset"]),
        "a golden for every selection form"
    );
    for (name, value) in &goldens {
        let errors: Vec<String> = validator.iter_errors(value).map(|e| e.to_string()).collect();
        assert!(
            errors.is_empty(),
            "golden {name} violates the schema: {errors:?}"
        );
        let parsed = parse_definition(name, value, &known())
            .unwrap_or_else(|refusals| panic!("golden {name} is refused: {refusals:?}"));
        assert_eq!(&parsed.name, name);
        let body: StartingPointDefinitionBody =
            serde_json::from_value(value.clone()).expect("body");
        assert_eq!(
            &serde_json::to_value(&body).expect("serialize"),
            value,
            "golden {name} does not round-trip through the configuration type"
        );
    }

    let cases = cases();
    assert_eq!(cases.len(), 6);
    for case in cases {
        let refusals = parse_definition("case", &case.faulty, &known())
            .expect_err(&format!("{} must be refused", case.what));
        // Vacuity guard: refused for its own named reason, once, naming its
        // field — not as a generic parse error.
        assert_eq!(
            refusals.len(),
            1,
            "{}: one fault, one refusal: {refusals:?}",
            case.what
        );
        assert_eq!(
            refusals[0].reason, case.reason,
            "{}: {refusals:?}",
            case.what
        );
        assert_ne!(
            refusals[0].reason,
            RefusalReason::SchemaViolation,
            "{}",
            case.what
        );
        assert_eq!(refusals[0].field, case.field, "{}: {refusals:?}", case.what);
        assert!(
            refusals[0].to_string().contains(case.field.split(", ").next().unwrap()),
            "{}: the diagnostic names the field: {}",
            case.what,
            refusals[0]
        );
        if case.reason == RefusalReason::EnforcedPathIsolation {
            assert!(
                refusals[0].message.contains("NSP-AREQ11")
                    && refusals[0].message.contains("whole repositories"),
                "the refusal names the version-1 limit: {}",
                refusals[0].message
            );
        }
        assert_eq!(
            validator.is_valid(&case.faulty),
            !case.schema_refuses,
            "{}: the published schema agrees with the validator",
            case.what
        );
        // Negative control: the same definition with the fault corrected
        // parses, and the schema accepts it.
        parse_definition("case", &case.corrected, &known())
            .unwrap_or_else(|refusals| panic!("{} corrected must parse: {refusals:?}", case.what));
        assert!(
            validator.is_valid(&case.corrected),
            "{} corrected",
            case.what
        );
    }
}
