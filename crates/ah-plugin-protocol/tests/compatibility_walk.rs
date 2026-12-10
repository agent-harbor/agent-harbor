// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The compatibility checker walks each method's `params`, not only the
//! baseline's `$defs` (`specs/Plugin-Framework.md` § V1 Contract Freeze).
//!
//! A minor is breaking when it rejects a packet the baseline accepted. The
//! checker used to compare only the `required` sets and property types of
//! the `$defs` entries the baseline already had, so a constraint a candidate
//! added below a property the baseline left free-form (or inside a new
//! definition such a property now references), a `required` inside an inline
//! object, a `type` on a property that had none, an `items` on an array that
//! had none and a narrowed `enum` all passed as `Compatible`. Each test below
//! builds one such candidate and checks that the walk names its kind, and each
//! additive control checks that the walk does not flag what the guarantee
//! allows: a new optional field, a new definition, a new method, a widened
//! `enum`.

use ah_plugin_protocol::conformance::{
    self, BreakKind, BreakingChange, Compatibility, check_compatibility,
};
use ah_plugin_protocol::schema;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A minimal contract in the shape of the shared schema: one `if`/`then`
/// branch per method, each pointing the method's `params` at a definition.
fn contract(methods: &[(&str, &str)], defs: Value) -> Value {
    let branches: Vec<Value> = methods
        .iter()
        .map(|(method, def)| {
            json!({
                "if": { "properties": { "method": { "const": method } }, "required": ["method"] },
                "then": { "properties": { "params": { "$ref": format!("#/$defs/{def}") } } }
            })
        })
        .collect();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["method", "params"],
        "properties": {
            "method": { "type": "string" },
            "params": { "type": "object" }
        },
        "allOf": branches,
        "$defs": defs
    })
}

/// The baseline every synthetic test starts from: `cfg/set` whose params
/// carry a free-form object, an inline structured object, an untyped field,
/// an array with no `items`, an enum and a reference to a shared definition.
fn baseline() -> Value {
    contract(
        &[("cfg/set", "CfgParams")],
        json!({
            "CfgParams": {
                "type": "object",
                "required": ["name"],
                "properties": {
                    "name": { "type": "string" },
                    "extra": { "type": "object" },
                    "nested": {
                        "type": "object",
                        "properties": { "a": { "type": "string" } }
                    },
                    "anything": { "description": "untyped" },
                    "list": { "type": "array" },
                    "mode": { "type": "string", "enum": ["fast", "slow"] },
                    "target": { "$ref": "#/$defs/Target" },
                    "tree": { "$ref": "#/$defs/Tree" }
                },
                "additionalProperties": true
            },
            "Target": {
                "type": "object",
                "properties": { "id": { "type": "string" } }
            },
            "Tree": {
                "type": "object",
                "properties": {
                    "children": { "type": "array", "items": { "$ref": "#/$defs/Tree" } }
                }
            }
        }),
    )
}

/// Checks `candidate` against [`baseline`] with no goldens, so every finding
/// comes from the structural walk.
fn verdict(candidate: &Value) -> Compatibility {
    check_compatibility(&baseline(), &BTreeMap::new(), candidate)
}

/// The findings of one kind, as `(location, detail)`.
fn of_kind(verdict: &Compatibility, kind: BreakKind) -> Vec<&BreakingChange> {
    verdict.changes().iter().filter(|c| c.kind == kind).collect()
}

/// Asserts that `verdict` is breaking and every finding is `kind` at
/// `location`, so a test proves the kind it names and nothing else.
fn assert_only(verdict: &Compatibility, kind: BreakKind, location: &str) {
    assert!(
        verdict.is_breaking(),
        "expected {kind:?} at {location}, got Compatible"
    );
    for change in verdict.changes() {
        assert_eq!(
            (change.kind, change.location.as_str()),
            (kind, location),
            "unexpected finding: {change:?}"
        );
    }
}

#[test]
fn baseline_is_compatible_with_itself() {
    assert_eq!(verdict(&baseline()), Compatibility::Compatible);
}

// ---------------------------------------------------------------------------
// The issue's own case: protocol 1.1 as first written for M9.
// ---------------------------------------------------------------------------

/// The recorded 1.0 schema, pinned by the SHA-256 its baseline carried.
fn recorded_1_0() -> (Value, BTreeMap<String, Value>) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1-baseline");
    let text = std::fs::read_to_string(dir.join("plugin-protocol-1.0.schema.json")).unwrap();
    assert_eq!(
        conformance::sha256_hex(text.as_bytes()),
        "89d850243e4a2b06f36c86cef254ce7f1c074f66a3132f3bb822d4665b556345",
        "the recorded 1.0 schema is the one the 1.0 baseline pinned"
    );
    let frozen: conformance::FrozenBaseline =
        serde_json::from_str(&std::fs::read_to_string(dir.join("contract-v1.0.json")).unwrap())
            .unwrap();
    let goldens = conformance::load_goldens()
        .into_iter()
        .filter(|(name, _)| frozen.goldens.contains_key(name))
        .collect();
    (serde_json::from_str(&text).unwrap(), goldens)
}

/// 1.1 as first written typed `contributes.slots` as an array of a new
/// `SlotContribution` with `required: ["id", "location"]`. A 1.0 plugin's
/// `hello` with `slots: [{ "id": "ci-badge" }]` was valid under 1.0 and is
/// rejected under it, and no 1.0 golden carries such a slot, so only the walk
/// can see the break.
#[test]
fn slot_contribution_required_under_free_form_contributes_is_breaking() {
    let (schema_1_0, goldens_1_0) = recorded_1_0();
    let mut candidate = schema::schema_value();
    candidate["$defs"]["SlotContribution"]["type"] = json!("object");
    candidate["$defs"]["SlotContribution"]["required"] = json!(["id", "location"]);
    candidate["$defs"]["PluginManifest"]["properties"]["contributes"]["properties"]["slots"]["type"] =
        json!("array");

    // The packet the issue names: valid under 1.0, rejected by this 1.1.
    let mut hello = conformance::load_goldens()["hello_slots"].clone();
    hello["params"]["protocol"] = json!("1.0");
    hello["params"]["plugins"][0]["contributes"]["slots"] = json!([{ "id": "ci-badge" }]);
    assert!(jsonschema::validator_for(&schema_1_0).unwrap().is_valid(&hello));
    assert!(!jsonschema::validator_for(&candidate).unwrap().is_valid(&hello));

    let verdict = check_compatibility(&schema_1_0, &goldens_1_0, &candidate);
    assert!(
        verdict.is_breaking(),
        "a 1.1 that rejects a 1.0 hello is breaking"
    );
    let slots = of_kind(&verdict, BreakKind::AddedTypedProperty)
        .into_iter()
        .find(|c| c.location == "PluginManifest.contributes.slots")
        .unwrap_or_else(|| panic!("slots flagged: {:?}", verdict.changes()));
    for constraint in [
        "gained `type`",
        "slots[].id` became required",
        "slots[].location` became required",
    ] {
        assert!(
            slots.detail.contains(constraint),
            "{constraint} in {}",
            slots.detail
        );
    }
    assert!(
        of_kind(&verdict, BreakKind::GoldenRejected).is_empty(),
        "no 1.0 golden sees it"
    );
}

// ---------------------------------------------------------------------------
// One test per kind the walk adds.
// ---------------------------------------------------------------------------

/// A `type` on a property that had none rejects values of other types.
#[test]
fn added_type_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["anything"]["type"] = json!("string");
    assert_only(&verdict(&cand), BreakKind::AddedType, "CfgParams.anything");
}

/// A `required` inside an inline object, not at a definition's root.
#[test]
fn required_in_an_inline_object_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["nested"]["required"] = json!(["a"]);
    assert_only(
        &verdict(&cand),
        BreakKind::NewRequiredField,
        "CfgParams.nested",
    );
}

/// A `required` inside an object the baseline left free-form.
#[test]
fn required_under_a_free_form_object_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["extra"]["required"] = json!(["b"]);
    assert_only(
        &verdict(&cand),
        BreakKind::NewRequiredField,
        "CfgParams.extra",
    );
}

/// Typed `properties` under an object the baseline left free-form.
#[test]
fn typed_property_under_a_free_form_object_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["extra"]["properties"] =
        json!({ "level": { "type": "integer" } });
    let v = verdict(&cand);
    assert_only(&v, BreakKind::AddedTypedProperty, "CfgParams.extra.level");
    assert!(
        v.changes()[0].detail.contains("gained `type`"),
        "{:?}",
        v.changes()
    );
}

/// The constraint can sit in a new definition the free-form property now
/// references; the walk follows the reference.
#[test]
fn typed_property_through_a_new_definition_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["extra"]["properties"] =
        json!({ "limits": { "$ref": "#/$defs/Limits" } });
    cand["$defs"]["Limits"] = json!({
        "properties": { "max": { "type": "number" } }
    });
    let v = verdict(&cand);
    assert_only(&v, BreakKind::AddedTypedProperty, "CfgParams.extra.limits");
    assert!(v.changes()[0].detail.contains("max"), "{:?}", v.changes());
}

/// `items` on an array that had none rejects arrays of other elements.
#[test]
fn added_items_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["list"]["items"] = json!({ "type": "string" });
    assert_only(&verdict(&cand), BreakKind::AddedItems, "CfgParams.list[]");
}

/// A constraint added inside an existing `items` is found at its path.
#[test]
fn constraint_inside_existing_items_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["Tree"]["properties"]["label"] = json!({ "type": "string" });
    cand["$defs"]["Tree"]["required"] = json!(["label"]);
    assert_only(&verdict(&cand), BreakKind::NewRequiredField, "Tree");
}

/// Removing a value from an `enum` rejects the producers that send it.
#[test]
fn narrowed_enum_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["mode"]["enum"] = json!(["fast"]);
    let v = verdict(&cand);
    assert_only(&v, BreakKind::NarrowedEnum, "CfgParams.mode");
    assert!(v.changes()[0].detail.contains("slow"), "{:?}", v.changes());
}

/// An `enum` where the baseline had none narrows the field too.
#[test]
fn added_enum_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["CfgParams"]["properties"]["name"]["enum"] = json!(["a", "b"]);
    assert_only(&verdict(&cand), BreakKind::NarrowedEnum, "CfgParams.name");
}

/// A method whose `params` now point at a new, stricter definition: no
/// baseline `$defs` entry changed, so only the walk from `params` finds it.
#[test]
fn params_retargeted_to_a_stricter_definition_is_breaking() {
    let mut cand = baseline();
    let mut strict = cand["$defs"]["CfgParams"].clone();
    strict["required"] = json!(["name", "mode"]);
    cand["$defs"]["CfgParamsV2"] = strict;
    cand["allOf"][0]["then"]["properties"]["params"]["$ref"] = json!("#/$defs/CfgParamsV2");
    assert_only(
        &verdict(&cand),
        BreakKind::NewRequiredField,
        "cfg/set.params",
    );
}

/// A property that now references a stricter new definition.
#[test]
fn reference_retargeted_to_a_stricter_definition_is_breaking() {
    let mut cand = baseline();
    cand["$defs"]["StrictTarget"] = json!({
        "type": "object",
        "required": ["id"],
        "properties": { "id": { "type": "string" } }
    });
    cand["$defs"]["CfgParams"]["properties"]["target"]["$ref"] = json!("#/$defs/StrictTarget");
    assert_only(
        &verdict(&cand),
        BreakKind::NewRequiredField,
        "CfgParams.target",
    );
}

// ---------------------------------------------------------------------------
// Additive controls: what the guarantee allows stays Compatible.
// ---------------------------------------------------------------------------

#[test]
fn additive_changes_stay_compatible() {
    let mut cand = baseline();
    let params = &mut cand["$defs"]["CfgParams"]["properties"];
    // A new optional field on an object that already listed its fields.
    params["priority"] = json!({ "type": "number" });
    params["nested"]["properties"]["b"] = json!({ "type": "boolean" });
    // A widened enum.
    params["mode"]["enum"] = json!(["fast", "slow", "auto"]);
    // A documented but unconstrained property under the free-form object.
    params["extra"]["properties"] = json!({ "note": { "description": "free text" } });
    // A new definition and a new method that uses it.
    cand["$defs"]["NewParams"] =
        json!({ "type": "object", "required": ["x"], "properties": { "x": { "type": "string" } } });
    let mut with_method = contract(
        &[("cfg/set", "CfgParams"), ("new/thing", "NewParams")],
        json!({}),
    );
    with_method["$defs"] = cand["$defs"].clone();
    assert_eq!(verdict(&with_method), Compatibility::Compatible);
}
