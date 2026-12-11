// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Merging a profile's layers under the field rules (`merge.rs`,
//! `specs/Execution-Profiles.md` § "Merge and narrowing rules").

use ah_execution_profiles::{ExecutionProfileCatalog, LaunchSettings, resolve_contract};
use ah_rest_api_contract::DiagnosticCode;
use config_core::Scope;
use serde_json::{Value, json};

use crate::support::{layer, layer_origin, loaded, profile};

/// A conflict found while merging the layers is a diagnostic of the resolved
/// profile that blocks the launch: two layers setting budgets in different
/// units cannot narrow one another ("a ceiling in one unit cannot narrow a
/// ceiling in another"), and the diagnostic names both layers.
///
/// Kills `merge.rs` `Merged::take_diagnostics` → `vec![]`.
#[test]
fn test_merge_a_conflict_between_layers_blocks_the_launch() {
    let config = loaded(&[
        layer(
            Scope::DbOrg,
            json!({ "triage": { "budget": { "unit": "usd", "total": 10.0 } } }),
        ),
        layer(
            Scope::DbTeam,
            json!({ "triage": { "budget": { "unit": "tokens", "total": 5000.0 } } }),
        ),
    ]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    let mismatch = profile
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::BudgetUnitMismatch)
        .unwrap_or_else(|| panic!("no budget-unit-mismatch: {:?}", profile.diagnostics));
    assert_eq!(mismatch.field, "budget");
    assert!(mismatch.is_error());
    assert_eq!(mismatch.origins.len(), 2, "{:?}", mismatch.origins);
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(!contract.is_launchable(), "{:?}", contract.diagnostics);
    // Negative control: the same units narrow to the lower ceiling.
    let config = loaded(&[
        layer(
            Scope::DbOrg,
            json!({ "triage": { "budget": { "unit": "usd", "total": 10.0 } } }),
        ),
        layer(
            Scope::DbTeam,
            json!({ "triage": { "budget": { "unit": "usd", "total": 5.0 } } }),
        ),
    ]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    assert_eq!(contract.body().budget.map(|b| b.total), Some(5.0));
}

/// `tools.per-adapter` is a grant: layers intersect it per install. An
/// install one layer leaves out is dropped, each install keeps the tools
/// every layer grants it, and a repeated tool is one grant.
///
/// Kills `merge.rs` `string_map` replaced with `Ok(BTreeMap::from_iter(..))`.
#[test]
fn test_merge_per_adapter_tools_intersect_per_install() {
    let single = profile(vec![(
        layer_origin("db-org", "configured"),
        json!({ "tools": { "per-adapter": {
            "github": ["list_issues", "create_issue", "list_issues"],
            "slack": ["post_message"],
        } } }),
    )]);
    assert!(single.diagnostics.is_empty(), "{:?}", single.diagnostics);
    assert_eq!(
        single.merged.field("tools.per-adapter").expect("set").value,
        json!({ "github": ["list_issues", "create_issue"], "slack": ["post_message"] })
    );

    let layered = profile(vec![
        (
            layer_origin("db-org", "configured"),
            json!({ "tools": { "per-adapter": {
                "github": ["list_issues", "create_issue"],
                "slack": ["post_message"],
            } } }),
        ),
        (
            layer_origin("db-team", "configured"),
            json!({ "tools": { "per-adapter": { "github": ["create_issue", "merge_pr"] } } }),
        ),
    ]);
    let field = layered.merged.field("tools.per-adapter").expect("set");
    assert_eq!(field.value, json!({ "github": ["create_issue"] }));
    assert_eq!(field.origins.len(), 2, "both layers shaped it");
}

/// A `max-runtime` is a duration whichever layer sets it: the value of a lone
/// layer is checked and normalized exactly as a narrowed one is (rendered in
/// its largest exact unit), and one that is not a duration is a field-level
/// diagnostic, not a value the run gets.
///
/// Kills `merge.rs` deletion of the `MergeRule::Narrow(NarrowKind::Runtime)`
/// arm of `first_value`.
#[test]
fn test_merge_a_lone_max_runtime_is_checked_and_normalized() {
    let resolve = |runtime: &str| {
        let config = loaded(&[layer(
            Scope::DbTeam,
            json!({ "triage": { "max-runtime": runtime } }),
        )]);
        ExecutionProfileCatalog::from_config(&config)
            .resolve("triage")
            .expect("defined")
    };
    let profile = resolve("120m");
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    assert_eq!(
        profile.merged.field("max-runtime").expect("set").value,
        json!("2h")
    );

    let invalid = resolve("soon");
    let diagnostic = invalid
        .diagnostics
        .iter()
        .find(|d| d.field == "max-runtime")
        .unwrap_or_else(|| panic!("no max-runtime diagnostic: {:?}", invalid.diagnostics));
    assert_eq!(diagnostic.code, DiagnosticCode::InvalidValue);
    assert!(invalid.merged.field("max-runtime").is_none());
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(invalid),
        ..LaunchSettings::default()
    });
    assert!(!contract.is_launchable());
}

/// Executor requirements and required hosts accumulate ("only added") as
/// sets: a requirement a layer lists twice is one requirement, and a
/// requirement or host a later layer repeats adds nothing.
///
/// Kills `merge.rs` deletion of the `MergeRule::Accumulate` arm of
/// `first_value` and of its `Value::Array(items)` arm; `dedupe_values` → `vec![]`
/// and deletion of its `!`; and in `combine`, `==` → `!=` (the
/// `executor.requires` test), `&&` → `||` and deletion of `!`.
#[test]
fn test_merge_a_repeated_executor_requirement_is_one_requirement() {
    let gpu = json!({ "feature": "gpu.cuda" });
    let kvm = json!({ "feature": "vm.kvm" });
    let config = loaded(&[layer(
        Scope::DbTeam,
        json!({ "triage": { "executor": { "requires": [gpu, kvm, gpu] } } }),
    )]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    assert_eq!(
        profile.merged.field("executor.requires").expect("set").value,
        json!([gpu, kvm])
    );
    // A second layer only adds: what it repeats (a requirement, a host) adds
    // nothing, and it is no schema fault.
    let config = loaded(&[
        layer(
            Scope::DbOrg,
            json!({ "triage": { "executor": { "requires": [gpu], "required-hosts": ["h1"] } } }),
        ),
        layer(
            Scope::DbTeam,
            json!({ "triage": { "executor": {
                "requires": [gpu, kvm],
                "required-hosts": ["h1", "h2"],
            } } }),
        ),
    ]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    assert_eq!(
        profile.merged.field("executor.requires").expect("set").value,
        json!([gpu, kvm])
    );
    assert_eq!(
        profile.merged.field("executor.required-hosts").expect("set").value,
        json!(["h1", "h2"])
    );
}

/// A grant lists each entry once: an entry the first layer repeats is one
/// grant, exactly as the intersection with a later layer would leave it.
///
/// Kills `merge.rs` match guard `path != "executor.requires"` → `false` in
/// `first_value`.
#[test]
fn test_merge_a_repeated_grant_entry_is_one_grant() {
    let config = loaded(&[layer(
        Scope::DbTeam,
        json!({ "triage": {
            "repositories": ["api", "web", "api"],
            "capabilities": ["issues.read", "issues.comment", "issues.read"],
        } }),
    )]);
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    assert!(profile.diagnostics.is_empty(), "{:?}", profile.diagnostics);
    assert_eq!(
        profile.merged.field("repositories").expect("set").value,
        json!(["api", "web"])
    );
    assert_eq!(
        profile.merged.field("capabilities").expect("set").value,
        json!(["issues.read", "issues.comment"])
    );
}

/// `max-runtime` narrows: the stricter of two layers' runtimes applies,
/// whichever of them has the higher precedence, and narrowing is no fault.
///
/// Kills `merge.rs` deletion of the `(Some(a), Some(Ok(b)))` arm of `narrow`.
#[test]
fn test_merge_max_runtime_keeps_the_stricter_layer() {
    for (org, team) in [("3h", "90m"), ("90m", "3h")] {
        let config = loaded(&[
            layer(Scope::DbOrg, json!({ "triage": { "max-runtime": org } })),
            layer(Scope::DbTeam, json!({ "triage": { "max-runtime": team } })),
        ]);
        let profile = ExecutionProfileCatalog::from_config(&config)
            .resolve("triage")
            .expect("defined");
        assert!(
            profile.diagnostics.is_empty(),
            "{org}/{team}: {:?}",
            profile.diagnostics
        );
        let field = profile.merged.field("max-runtime").expect("set");
        assert_eq!(field.value, json!("90m"), "{org}/{team}");
        assert_eq!(field.origins.len(), 2, "both layers shaped it");
    }
}

/// Two network allowances meet at the widest allowance within both. An
/// allowlist and a brokered allowance are unordered and meet at no egress: the
/// run gets none, and a warning naming both layers says so. Narrowing within
/// the order (to an allowlist, or to `none` that one layer asked for) is
/// silent.
///
/// Kills `merge.rs` `==` → `!=`, `&&` → `||` and `!=` → `==` in `narrow` (the
/// `network-narrowed-to-none` warning).
#[test]
fn test_merge_unordered_network_allowances_meet_at_none_with_a_warning() {
    let resolve = |org: Value, team: Value| {
        let config = loaded(&[
            layer(Scope::DbOrg, json!({ "triage": { "network": org } })),
            layer(Scope::DbTeam, json!({ "triage": { "network": team } })),
        ]);
        ExecutionProfileCatalog::from_config(&config)
            .resolve("triage")
            .expect("defined")
    };
    let allowlist = json!({ "mode": "allowlist", "allowlist": ["a.example"] });

    let unordered = resolve(allowlist.clone(), json!({ "mode": "brokered" }));
    assert_eq!(
        unordered.merged.field("network").expect("set").value,
        json!({ "mode": "none" })
    );
    assert_eq!(
        unordered.diagnostics.len(),
        1,
        "{:?}",
        unordered.diagnostics
    );
    let warning = &unordered.diagnostics[0];
    assert_eq!(
        (warning.field.as_str(), warning.code),
        ("network", DiagnosticCode::NetworkNarrowedToNone)
    );
    assert!(
        !warning.is_error(),
        "the run gets no egress; it is not refused"
    );
    assert_eq!(warning.origins.len(), 2, "{:?}", warning.origins);

    for (org, team, expected) in [
        (
            json!({ "mode": "host" }),
            allowlist.clone(),
            allowlist.clone(),
        ),
        (
            allowlist.clone(),
            json!({ "mode": "none" }),
            json!({ "mode": "none" }),
        ),
    ] {
        let ordered = resolve(org.clone(), team.clone());
        assert!(
            ordered.diagnostics.is_empty(),
            "{org} then {team}: {:?}",
            ordered.diagnostics
        );
        assert_eq!(
            ordered.merged.field("network").expect("set").value,
            expected
        );
    }
}
