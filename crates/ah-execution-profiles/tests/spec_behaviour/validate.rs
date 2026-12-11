// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Validating one contribution (`validate.rs`): every failing field is a
//! field-level diagnostic naming the field, and the field is dropped so the
//! rest of the contribution still applies.

use ah_execution_profiles::validate::validate_contribution;
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic, FieldOrigin};
use serde_json::{Map, Value, json};

use crate::support::table;

/// `value` validated as a contribution of an explicit override.
fn validated(value: Value) -> (Map<String, Value>, Vec<FieldDiagnostic>) {
    validate_contribution(&table(value), &FieldOrigin::Override)
}

/// The one diagnostic of `diagnostics`.
fn only(diagnostics: &[FieldDiagnostic]) -> &FieldDiagnostic {
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    &diagnostics[0]
}

/// A schema failure is a field-level diagnostic at the failing value's
/// dotted path, saying what is wrong without quoting the value: a value of
/// the wrong type "has the wrong type" (the second entry of `capabilities` is
/// `capabilities.1`), and a value of none of a field's permitted shapes
/// "matches none of the permitted shapes". The field is dropped and its
/// siblings are kept.
///
/// Kills `validate.rs` `dotted` → `String::new()` and the deletions of the
/// `K::Type { .. }` and `K::AnyOf | K::OneOfNotValid | K::OneOfMultipleValid`
/// arms of `problem`.
#[test]
fn test_validate_schema_failures_name_the_field_and_the_problem() {
    let (valid, diagnostics) = validated(json!({
        "capabilities": ["issues.read", 7],
        "repositories": ["api"],
    }));
    let diagnostic = only(&diagnostics);
    assert_eq!(diagnostic.field, "capabilities.1");
    assert_eq!(diagnostic.code, DiagnosticCode::SchemaViolation);
    assert_eq!(diagnostic.message, "has the wrong type");
    assert!(
        !valid.contains_key("capabilities") && valid.contains_key("repositories"),
        "{valid:?}"
    );

    let (valid, diagnostics) = validated(json!({ "network": "wide", "repositories": ["api"] }));
    let diagnostic = only(&diagnostics);
    assert_eq!(diagnostic.field, "network");
    assert_eq!(diagnostic.message, "matches none of the permitted shapes");
    assert!(
        !valid.contains_key("network") && valid.contains_key("repositories"),
        "{valid:?}"
    );
}

/// A failing field of a split table (`tools`, `executor`) is dropped on its
/// own: the rest of the table still applies.
///
/// Kills `validate.rs` match guard `SPLIT_TABLES.contains(&outer)` → `false` in
/// `remove_field`.
#[test]
fn test_validate_a_failing_split_table_field_is_dropped_alone() {
    let (valid, diagnostics) = validated(json!({
        "executor": {
            "fleet": { "mode": "single", "requiredHosts": ["h1"] },
            "required-hosts": ["h1"],
        },
    }));
    assert_eq!(only(&diagnostics).field, "executor.fleet");
    assert_eq!(valid["executor"], json!({ "required-hosts": ["h1"] }));
}

/// The executor's REST-shaped fields are checked: hosts belong in
/// `executor.required-hosts` and `executor.optional-hosts`, not in the fleet
/// object (either list is refused there), and every requirement must be a
/// feature requirement.
///
/// Kills `validate.rs` match guard `SPLIT_TABLES.contains(&outer)` → `false` in
/// `get_field`, and in `validate_contribution` `||` → `&&` and deletion of `!`
/// (the fleet's hosts).
#[test]
fn test_validate_executor_fleet_hosts_and_requirements_are_checked() {
    for fleet in [
        json!({ "mode": "single", "requiredHosts": ["h1"] }),
        json!({ "mode": "single", "optionalHosts": ["h2"] }),
    ] {
        let (valid, diagnostics) = validated(json!({ "executor": { "fleet": fleet.clone() } }));
        let diagnostic = only(&diagnostics);
        assert_eq!(
            (diagnostic.field.as_str(), diagnostic.code),
            ("executor.fleet", DiagnosticCode::ExclusiveFields),
            "{fleet}"
        );
        assert_eq!(valid["executor"], json!({}), "{fleet}");
    }
    let (_, diagnostics) = validated(json!({ "executor": { "fleet": { "mode": "multiOs" } } }));
    assert!(
        diagnostics.is_empty(),
        "a fleet without hosts: {diagnostics:?}"
    );

    let (_, diagnostics) = validated(json!({ "executor": { "requires": [{ "speed": "fast" }] } }));
    let diagnostic = only(&diagnostics);
    assert_eq!(diagnostic.field, "executor.requires");
    assert_eq!(diagnostic.code, DiagnosticCode::SchemaViolation);
}

/// An allowlist applies only to `mode = "allowlist"`, which needs one.
///
/// Kills `validate.rs` match guard `mode != NetworkSetting::Allowlist` →
/// `true` and `!=` → `==` in `validate_contribution`.
#[test]
fn test_validate_an_allowlist_belongs_to_the_allowlist_mode() {
    let (valid, diagnostics) =
        validated(json!({ "network": { "mode": "allowlist", "allowlist": ["a.example"] } }));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert!(valid.contains_key("network"));
    for mode in ["host", "brokered", "none"] {
        let (valid, diagnostics) =
            validated(json!({ "network": { "mode": mode, "allowlist": ["a.example"] } }));
        let diagnostic = only(&diagnostics);
        assert_eq!(
            (diagnostic.field.as_str(), diagnostic.code),
            ("network.allowlist", DiagnosticCode::InvalidValue),
            "{mode}"
        );
        assert!(!valid.contains_key("network"), "{mode}");
    }
    let (_, diagnostics) = validated(json!({ "network": { "mode": "allowlist" } }));
    assert_eq!(only(&diagnostics).field, "network.allowlist");
}
