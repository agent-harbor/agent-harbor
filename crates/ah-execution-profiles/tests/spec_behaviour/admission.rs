// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Admission's pure half (`specs/Execution-Profiles.md` § "Admission"):
//! sealing a resolved contract, authorizing its closure, and the digest that
//! makes equivalent settings from any caller one contract.

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_execution_profiles::admission::{SealInputs, child_contract, seal};
use ah_execution_profiles::contract::{
    LaunchSettings, ResolvedExecutionContract, resolve_contract,
};
use ah_execution_profiles::narrow::ParentUsage;
use ah_project_materializer::protocol::ClosureReason;
use ah_rest_api_contract::{DiagnosticCode, FieldOrigin, PinnedSandboxProfile, PreviewWorkspace};
use serde_json::{Value, json};

use crate::support::{layer_origin, planned, planned_repository, profile};

/// A contract resolved from one configured layer setting `fields`.
fn configured(fields: Value) -> ResolvedExecutionContract {
    resolve_contract(&LaunchSettings {
        profile: Some(profile(vec![(
            layer_origin("db-team", "configured"),
            fields,
        )])),
        ..LaunchSettings::default()
    })
}

fn workspace() -> PreviewWorkspace {
    PreviewWorkspace {
        id: "ws_01JABCDEFGHJKMNPQRSTVWXYZ0".into(),
        name: "monorepo".into(),
    }
}

/// A refusal names where the refused value came from: the layer that set the
/// workspace that did not resolve, the sandbox profile that was not pinned,
/// the projects no closure could be planned for. A diagnostic's origins are
/// "every origin involved" (`FieldDiagnostic::origins`), which is how an
/// operator finds the layer to fix.
///
/// Kills `admission.rs` `origins_of -> vec![]`.
#[test]
fn test_admission_seal_refusals_name_the_layer_that_set_the_field() {
    let origin = layer_origin("db-team", "configured");
    let contract = configured(json!({
        "workspace": "monorepo",
        "sandbox-profile": "strict",
        "projects": ["app"],
    }));
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    let refused = seal(&contract, &SealInputs::default()).expect_err("nothing resolved");
    for (field, code) in [
        ("workspace", DiagnosticCode::UnknownWorkspace),
        ("sandbox-profile", DiagnosticCode::UnknownSandboxProfile),
        ("projects", DiagnosticCode::ClosureUnavailable),
    ] {
        let diagnostic = refused
            .iter()
            .find(|d| d.field == field && d.code == code)
            .unwrap_or_else(|| panic!("no {code:?} on {field}: {refused:?}"));
        assert_eq!(
            diagnostic.origins,
            vec![origin.clone()],
            "the {field} refusal names the layer that set it"
        );
    }
}

/// Grant and requirement lists are sets: the sealed contract stores them
/// sorted, so the same settings listed in another order are the same
/// contract with the same digest ("equivalent settings from any caller have
/// the same digest"). That holds for the per-install tool lists of
/// `tools.per-adapter` too.
///
/// Kills `admission.rs` `sort_list` replaced with `()`, and the deletion of
/// its `Some(Value::Object(map))` arm.
#[test]
fn test_admission_equivalent_settings_seal_to_one_digest() {
    let ordered = configured(json!({
        "repositories": ["api", "web"],
        "capabilities": ["issues.comment", "issues.read"],
        "credential-refs": ["bot", "deploy"],
        "tools": {
            "adapter-installs": ["github", "slack"],
            "per-adapter": { "github": ["create_issue", "list_issues"] },
        },
        "executor": { "required-hosts": ["h1", "h2"] },
    }));
    let shuffled = configured(json!({
        "repositories": ["web", "api"],
        "capabilities": ["issues.read", "issues.comment"],
        "credential-refs": ["deploy", "bot"],
        "tools": {
            "adapter-installs": ["slack", "github"],
            "per-adapter": { "github": ["list_issues", "create_issue"] },
        },
        "executor": { "required-hosts": ["h2", "h1"] },
    }));
    let inputs = SealInputs {
        policy_revision: "sha256:policy".into(),
        ..SealInputs::default()
    };
    let a = seal(&ordered, &inputs).expect("admitted");
    let b = seal(&shuffled, &inputs).expect("admitted");
    assert_eq!(a.digest, b.digest, "the order of a set is not a setting");
    assert_eq!(a.canonical_json, b.canonical_json);
    let fields = &b.contract.fields;
    assert_eq!(fields.repositories, Some(vec!["api".into(), "web".into()]));
    assert_eq!(
        fields.capabilities,
        Some(vec!["issues.comment".into(), "issues.read".into()])
    );
    let tools = fields.tools.as_ref().expect("tools");
    assert_eq!(
        tools.per_adapter.as_ref().expect("per-adapter")["github"],
        vec!["create_issue".to_string(), "list_issues".to_string()]
    );
    assert_eq!(
        b.contract.grants.credential_refs,
        Some(vec!["bot".into(), "deploy".into()])
    );
}

/// Every repository the dependency closure adds must be inside the
/// repository grant: one outside it is `closure-outside-grant`, naming the
/// repository and why the closure added it, and nothing is admitted. A
/// closure inside the grant is pinned into the contract.
///
/// Kills `admission.rs` `delete ! in admit_closure` (which would refuse the
/// granted repositories and admit the ungranted one).
#[test]
fn test_admission_closure_outside_the_repository_grant_is_refused() {
    let contract = configured(json!({
        "workspace": "monorepo",
        "projects": ["app"],
        "repositories": ["app-repo", "shared"],
    }));
    let ws = workspace();
    let inside = planned(
        vec![
            planned_repository(
                "shared",
                vec![ClosureReason::Dependency {
                    of: "app-repo".into(),
                }],
            ),
            planned_repository(
                "app-repo",
                vec![ClosureReason::Project {
                    project: "app".into(),
                }],
            ),
        ],
        &[],
    );
    let sealed = seal(
        &contract,
        &SealInputs {
            workspace: Some(&ws),
            closure: Some(&inside),
            ..SealInputs::default()
        },
    )
    .expect("a closure inside the grant is admitted");
    let closure = sealed.contract.closure.expect("pinned");
    let ids: Vec<&str> = closure.repositories.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["app-repo", "shared"], "pinned, sorted by id");
    assert_eq!(closure.repositories[1].commit, "shared-commit");
    assert_eq!(closure.source_commit, "source-commit");

    let outside = planned(
        vec![
            planned_repository(
                "app-repo",
                vec![ClosureReason::Project {
                    project: "app".into(),
                }],
            ),
            planned_repository(
                "secrets",
                vec![ClosureReason::Dependency {
                    of: "app-repo".into(),
                }],
            ),
        ],
        &[],
    );
    let refused = seal(
        &contract,
        &SealInputs {
            workspace: Some(&ws),
            closure: Some(&outside),
            ..SealInputs::default()
        },
    )
    .expect_err("a dependency outside the grant is refused");
    let outside_grant: Vec<_> = refused
        .iter()
        .filter(|d| d.code == DiagnosticCode::ClosureOutsideGrant)
        .collect();
    assert_eq!(outside_grant.len(), 1, "{refused:?}");
    assert_eq!(outside_grant[0].field, "repositories");
    assert!(
        outside_grant[0].message.contains("secrets")
            && outside_grant[0].message.contains("dependency of app-repo"),
        "names the repository and why it was added: {}",
        outside_grant[0].message
    );
    assert!(
        !outside_grant[0].message.contains("adds app-repo"),
        "the granted repository is not refused: {}",
        outside_grant[0].message
    );
}

/// A pinned sandbox profile is admitted only when it is the profile the
/// contract names: the pin of another profile is `unknown-sandbox-profile`.
///
/// Kills `admission.rs` `!=` → `==` in `seal` (the pin's name check).
#[test]
fn test_admission_sandbox_pin_must_match_the_named_profile() {
    let contract = configured(json!({ "sandbox-profile": "strict" }));
    let pin = |name: &str| PinnedSandboxProfile {
        name: name.into(),
        revision: "sha256:sandbox".into(),
        kind: "static".into(),
    };
    let matching = pin("strict");
    let sealed = seal(
        &contract,
        &SealInputs {
            sandbox: Some(&matching),
            ..SealInputs::default()
        },
    )
    .expect("the named profile, pinned");
    assert_eq!(sealed.contract.sandbox, Some(matching.clone()));

    let other = pin("permissive");
    let refused = seal(
        &contract,
        &SealInputs {
            sandbox: Some(&other),
            ..SealInputs::default()
        },
    )
    .expect_err("another profile's pin does not admit this one");
    assert!(
        refused.iter().any(|d| d.code == DiagnosticCode::UnknownSandboxProfile),
        "{refused:?}"
    );
}

/// A contraction record of `cache_mode` keeping `remaining` and removing
/// `removed`, in the shape `specs/Named-Starting-Points.md` § "A contracted
/// session (NSP4)" states.
fn contraction(
    cache_mode: &str,
    remaining: &[&str],
    removed: &[&str],
) -> ah_rest_api_contract::ContractContraction {
    let removes = !removed.is_empty();
    ah_rest_api_contract::ContractContraction {
        starting_point: "trio".into(),
        artifact: "art-full".into(),
        cache_mode: cache_mode.into(),
        remaining_repositories: remaining.iter().map(|s| s.to_string()).collect(),
        removed_repositories: removed.iter().map(|s| s.to_string()).collect(),
        removed_artifacts: if removes && cache_mode == "composable" {
            vec!["art-gamma".into()]
        } else {
            Vec::new()
        },
        rebuilt_artifacts: if removes && cache_mode == "whole-workspace" {
            vec!["art-full".into()]
        } else {
            Vec::new()
        },
        reason: removes.then(|| "not admissible on gamma".to_string()),
        removal_reasons: Default::default(),
        focus: None,
    }
}

/// The record names both the starting point and its artifact: a record
/// missing either one is refused, whichever it is.
///
/// Kills `admission.rs` `replace || with &&` in `contraction_refusals` (the
/// starting point / artifact check).
#[test]
fn test_admission_contraction_names_its_starting_point_and_artifact() {
    use ah_execution_profiles::admission::contraction_refusals;
    let well_formed = contraction("composable", &["alpha", "beta"], &["gamma"]);
    assert!(contraction_refusals(&well_formed, None).is_empty());
    let mut no_artifact = well_formed.clone();
    no_artifact.artifact = String::new();
    let mut no_starting_point = well_formed.clone();
    no_starting_point.starting_point = String::new();
    for record in [no_artifact, no_starting_point] {
        let refusals = contraction_refusals(&record, None);
        assert!(
            refusals.iter().any(|d| d.is_error()
                && d.code == DiagnosticCode::InvalidValue
                && d.message.contains("no starting point or no artifact")),
            "{record:?}: {refusals:?}"
        );
    }
}

/// A path focus removes no repository, "so it needs no reason (one may be
/// given)" (`specs/Named-Starting-Points.md` § NSP6): a focus-only record
/// that gives a reason is sealed, while a record without a focus that gives
/// a reason but removes nothing is refused.
///
/// Kills `admission.rs` `replace match guard contraction.focus.is_none()
/// with true` in `contraction_refusals`.
#[test]
fn test_admission_path_focus_may_give_a_reason_without_removing() {
    use ah_execution_profiles::admission::contraction_refusals;
    let mut focused = contraction("composable", &["alpha", "beta"], &[]);
    focused.focus = Some(ah_rest_api_contract::ContractPathFocus {
        repository: "alpha".into(),
        prefixes: vec!["packages/a".into()],
        isolation: "focus-only".into(),
    });
    focused.reason = Some("focus on packages/a".into());
    let refusals = contraction_refusals(&focused, None);
    assert!(refusals.is_empty(), "{refusals:?}");

    let mut idle = contraction("composable", &["alpha", "beta"], &[]);
    idle.reason = Some("why".into());
    let refusals = contraction_refusals(&idle, None);
    assert!(
        refusals.iter().any(|d| d.message.contains("removes nothing")),
        "{refusals:?}"
    );
}

/// A session over the full selection records an empty contraction: "nothing
/// removed, no artifact removed or rebuilt". A record that removes no
/// repository (and focuses on none) but lists a removed artifact, or a
/// rebuilt one, is refused.
///
/// Kills `admission.rs` `replace || with &&` in `contraction_refusals`
/// (`touches_artifacts`).
#[test]
fn test_admission_full_selection_removes_and_rebuilds_no_artifact() {
    use ah_execution_profiles::admission::contraction_refusals;
    let empty = contraction("composable", &["alpha", "beta", "gamma"], &[]);
    assert!(contraction_refusals(&empty, None).is_empty());

    let mut removes_artifact = empty.clone();
    removes_artifact.removed_artifacts = vec!["art-gamma".into()];
    let mut rebuilds_artifact = contraction("whole-workspace", &["alpha", "beta", "gamma"], &[]);
    rebuilds_artifact.rebuilt_artifacts = vec!["art-full".into()];
    for record in [removes_artifact, rebuilds_artifact] {
        let refusals = contraction_refusals(&record, None);
        assert!(
            refusals
                .iter()
                .any(|d| d.message.contains("removes or rebuilds artifacts but no repository")),
            "{record:?}: {refusals:?}"
        );
    }
}

/// A stored contract is verified against its content address when it is read
/// back: the record as sealed reads back as the same contract, and a record
/// whose digest is not its content is refused rather than launched.
///
/// Kills `admission.rs` `replace != with ==` in `verify_stored`.
#[test]
fn test_admission_stored_contract_is_verified_against_its_digest() {
    use ah_execution_profiles::admission::verify_stored;
    let contract = configured(json!({ "capabilities": ["issues.read"] }));
    let sealed = seal(
        &contract,
        &SealInputs {
            policy_revision: "sha256:policy".into(),
            ..SealInputs::default()
        },
    )
    .expect("admitted");
    let read = verify_stored(&sealed.digest, &sealed.canonical_json).expect("verified");
    assert_eq!(read, sealed.contract);

    let tampered = sealed.canonical_json.replace("issues.read", "pulls.merge");
    assert_ne!(tampered, sealed.canonical_json);
    let refusal = verify_stored(&sealed.digest, &tampered).expect_err("tampered");
    assert!(refusal.contains("does not match its content"), "{refusal}");
    let other = verify_stored("sha256:0000", &sealed.canonical_json).expect_err("wrong digest");
    assert!(other.contains("does not match its content"), "{other}");
}

/// A child's contract traces each field to where it came from: a field the
/// child inherits unchanged comes from the parent, a field the child narrowed
/// comes from the child ("every field the child inherits unchanged has the
/// origin `parent`").
///
/// Kills `admission.rs` `child_contract` `==` → `!=` (the origin choice).
#[test]
fn test_admission_child_contract_traces_inherited_fields_to_the_parent() {
    let parent = configured(json!({
        "repositories": ["api", "web"],
        "capabilities": ["issues.comment", "issues.read"],
    }));
    let sealed = seal(&parent, &SealInputs::default()).expect("the parent seals");
    let narrowed: ExecutionProfileBody =
        serde_json::from_value(json!({ "capabilities": ["issues.read"] })).expect("a body");
    let child = child_contract(
        &sealed.contract,
        ParentUsage::default(),
        &narrowed,
        |path| FieldOrigin::Inline {
            field: path.to_string(),
        },
    )
    .expect("a subset narrows");
    let origins = child.origins();
    assert_eq!(
        origins.get("capabilities"),
        Some(&vec![FieldOrigin::Inline {
            field: "capabilities".into()
        }]),
        "{origins:?}"
    );
    assert_eq!(
        origins.get("repositories"),
        Some(&vec![FieldOrigin::Parent]),
        "{origins:?}"
    );
    assert_eq!(
        child.body().capabilities,
        Some(vec!["issues.read".to_string()])
    );
    assert_eq!(
        child.body().repositories,
        sealed.contract.fields.repositories
    );
}
