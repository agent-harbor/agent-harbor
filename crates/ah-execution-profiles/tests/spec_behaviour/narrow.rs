// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Narrowing a child from its parent's contract (`narrow.rs`,
//! `specs/Execution-Profiles.md` § "Merge and narrowing rules": "grants and
//! the network allowance must be within the parent's; executor requirements
//! are the parent's plus the child's; … the envelope fields … cannot change;
//! permission flags can only be turned off").

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_execution_profiles::narrow::{ParentUsage, narrow_child, requirement_set};
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic};
use serde_json::{Value, json};

use crate::support::has;

fn body(value: Value) -> ExecutionProfileBody {
    serde_json::from_value(value).expect("a profile body")
}

fn narrowed(parent: &Value, child: &Value) -> Result<ExecutionProfileBody, Vec<FieldDiagnostic>> {
    narrow_child(
        &body(parent.clone()),
        ParentUsage::default(),
        &body(child.clone()),
    )
}

/// Permission flags can only be turned off: a child that leaves a flag unset
/// keeps the parent's (an unset parent allows nothing), a child may turn an
/// allowed flag off, and a child that turns on what its parent does not
/// allow widens it.
///
/// Kills `narrow.rs` `narrow_flag -> Option<bool>` → `Some(true)`.
#[test]
fn test_narrow_permission_flags_can_only_be_turned_off() {
    let parent = json!({ "allow-lower-tier-sandbox": false, "allow-wildcard-egress": true });
    let child = narrowed(&parent, &json!({})).expect("nothing asked");
    assert_eq!(child.allow_lower_tier_sandbox, Some(false));
    assert_eq!(child.allow_wildcard_egress, Some(true));
    let child = narrowed(&parent, &json!({ "allow-wildcard-egress": false })).expect("off");
    assert_eq!(child.allow_wildcard_egress, Some(false));
    let unset = narrowed(&json!({}), &json!({})).expect("nothing asked");
    assert_eq!(unset.allow_lower_tier_sandbox, None);
    let widening = narrowed(&parent, &json!({ "allow-lower-tier-sandbox": true }))
        .expect_err("the parent does not allow it");
    assert!(
        has(
            &widening,
            "allow-lower-tier-sandbox",
            DiagnosticCode::WidensParent
        ),
        "{widening:?}"
    );
}

/// The envelope fields are the parent's: a child inherits them, may restate
/// them unchanged, and cannot change them.
///
/// Kills `narrow.rs` `inherited -> Option<T>` → `None`, and `&&` → `||` in
/// `inherited`.
#[test]
fn test_narrow_envelope_fields_are_inherited_unchanged() {
    let parent = json!({
        "workspace": "monorepo",
        "sandbox-profile": "strict",
        "workspace-path": "/work",
    });
    let child = narrowed(&parent, &json!({})).expect("an unset child inherits");
    assert_eq!(child.workspace.as_deref(), Some("monorepo"));
    assert_eq!(child.sandbox_profile.as_deref(), Some("strict"));
    assert_eq!(child.workspace_path.as_deref(), Some("/work"));
    let restated = narrowed(&parent, &json!({ "sandbox-profile": "strict" }))
        .expect("restating the parent's value changes nothing");
    assert_eq!(restated.sandbox_profile.as_deref(), Some("strict"));
    let changed = narrowed(&parent, &json!({ "sandbox-profile": "permissive" }))
        .expect_err("the envelope cannot change");
    assert!(
        has(&changed, "sandbox-profile", DiagnosticCode::WidensParent),
        "{changed:?}"
    );
    assert_eq!(changed.len(), 1, "only the changed field: {changed:?}");
}

/// Tool grants narrow like every grant: per install, a child may keep a subset
/// of the tools the parent was granted and inherits the parent's when unset;
/// a tool outside the parent's grant widens it.
///
/// Kills `narrow.rs` `narrow_tools -> Option<ProfileTools>` → `None`, and
/// deletion of `!` in `narrow_tools`.
#[test]
fn test_narrow_tool_grants_narrow_per_install() {
    let parent = json!({ "tools": {
        "adapter-installs": ["github", "slack"],
        "per-adapter": { "github": ["create_issue", "list_issues"] },
    } });
    let inherited = narrowed(&parent, &json!({})).expect("an unset child inherits");
    assert_eq!(inherited.tools, body(parent.clone()).tools);
    let child = narrowed(
        &parent,
        &json!({ "tools": {
            "adapter-installs": ["github"],
            "per-adapter": { "github": ["list_issues"] },
        } }),
    )
    .expect("a subset narrows");
    let tools = child.tools.expect("tools");
    assert_eq!(tools.adapter_installs, Some(vec!["github".to_string()]));
    assert_eq!(
        tools.per_adapter.expect("per-adapter")["github"],
        vec!["list_issues".to_string()]
    );
    let widening = narrowed(
        &parent,
        &json!({ "tools": { "per-adapter": { "github": ["list_issues", "merge_pr"] } } }),
    )
    .expect_err("merge_pr is outside the parent's grant");
    let diagnostic = widening
        .iter()
        .find(|d| d.field == "tools.per-adapter")
        .unwrap_or_else(|| panic!("{widening:?}"));
    assert_eq!(diagnostic.code, DiagnosticCode::WidensParent);
    assert!(
        diagnostic.message.contains("merge_pr"),
        "{}",
        diagnostic.message
    );
    assert!(
        !diagnostic.message.contains("list_issues"),
        "{}",
        diagnostic.message
    );
}

/// The fleet placement is part of the envelope: a child that names no fleet
/// keeps the parent's, and one that names another fleet widens it.
///
/// Kills `narrow.rs` `&&` → `||` in `narrow_executor`.
#[test]
fn test_narrow_the_fleet_placement_is_the_parents() {
    let parent = json!({ "executor": { "fleet": { "mode": "multiOs" } } });
    let child = narrowed(
        &parent,
        &json!({ "executor": { "required-hosts": ["h1"] } }),
    )
    .expect("a child naming no fleet keeps the parent's");
    let executor = child.executor.expect("executor");
    assert_eq!(
        executor.fleet,
        body(parent.clone()).executor.expect("executor").fleet
    );
    assert_eq!(executor.required_hosts, Some(vec!["h1".to_string()]));
    let moved = narrowed(
        &parent,
        &json!({ "executor": { "fleet": { "mode": "single" } } }),
    )
    .expect_err("another fleet");
    assert!(
        has(&moved, "executor.fleet", DiagnosticCode::WidensParent),
        "{moved:?}"
    );
}

/// A child may ask for exactly the runtime its parent has left; only more is
/// refused.
///
/// Kills `narrow.rs` `>` → `>=` in `narrow_runtime`.
#[test]
fn test_narrow_a_child_may_take_all_the_remaining_runtime() {
    let parent = body(json!({ "max-runtime": "1h" }));
    let usage = ParentUsage {
        spent: 0.0,
        elapsed_secs: 1_800,
    };
    let child = narrow_child(&parent, usage, &body(json!({ "max-runtime": "30m" })))
        .expect("exactly the remaining runtime");
    assert_eq!(child.max_runtime.as_deref(), Some("30m"));
    let refused = narrow_child(&parent, usage, &body(json!({ "max-runtime": "31m" })))
        .expect_err("more than remains");
    assert!(
        has(
            &refused,
            "max-runtime",
            DiagnosticCode::ExceedsParentRuntime
        ),
        "{refused:?}"
    );
}

/// The requirement set of an executor is its requirements as JSON text, and
/// an executor without requirements has none.
///
/// Kills `narrow.rs` `requirement_set` → `BTreeSet::from_iter([String::new()])`.
#[test]
fn test_narrow_requirement_set_lists_each_requirement() {
    let executor = body(json!({ "executor": { "requires": [
        { "feature": "gpu.cuda" },
        { "feature": "vm.kvm" },
    ] } }))
    .executor
    .expect("executor");
    let set = requirement_set(Some(&executor));
    assert_eq!(set.len(), 2, "{set:?}");
    assert!(
        set.contains(&json!({ "feature": "gpu.cuda" }).to_string()),
        "{set:?}"
    );
    assert!(requirement_set(None).is_empty());
}
