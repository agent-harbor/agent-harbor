// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inline-field normalization (`normalize.rs`, `specs/Execution-Profiles.md`
//! § "Inline-field normalization"): "Every existing launch shape splits
//! losslessly into an anonymous profile and caller-owned input: rebuilding the
//! request from the resolved contract and the input gives the original
//! parameters."

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_execution_profiles::normalize::{Tenancy, launch_request, normalize_create_task_request};
use ah_execution_profiles::{LaunchSettings, resolve_contract};
use ah_rest_api_contract::{CreateTaskRequest, DiagnosticCode};
use serde_json::{Value, json};

use crate::support::inline_request;

/// `launch` split into its anonymous profile and caller input, resolved as an
/// inline launch, and rebuilt.
fn rebuilt(launch: &CreateTaskRequest) -> CreateTaskRequest {
    let normalized =
        normalize_create_task_request(launch, Tenancy::SingleTenant).expect("normalizes");
    let contract = resolve_contract(&LaunchSettings {
        inline: Some(normalized.profile.clone()),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    contract.launch_request(&normalized.input).expect("launches")
}

/// Every execution field of a request survives the split and the rebuild:
/// the repository, runtime, workspace, sandbox (its profile as
/// `sandbox-profile`), delivery, the operator's sub-session envelope, the
/// fleet's hosts, executor requirements and the starting point.
///
/// Kills, in `normalize.rs`, `AnonymousProfile::contributions` → `vec![]` and
/// the deletion of its `Ok(Value::Object(table))` arm; `to_object` →
/// `Default::default()`; in `normalize_create_task_request` `!=` → `==`
/// (repository, sandbox rest), `==` → `!=` (tenancy), deletions of `!`
/// (hosts, requirements) and `||` → `&&` / deletion of `!` (fleet object); in
/// `launch_request` `||` → `&&` (workspace); and in `executor_fleet` `&&` →
/// `||` and → `Some(Default::default())`.
#[test]
fn test_normalize_every_execution_field_round_trips() {
    let full = json!({
        "budget": { "unit": "usd", "total": 2.5 },
        "repo": { "mode": "git", "url": "https://forge.example/app.git", "branch": "main" },
        "runtime": { "type": "devcontainer", "devcontainer_path": ".devcontainer/devcontainer.json" },
        "workspace": { "id": "ws_01JABCDEFGHJKMNPQRSTVWXYZ0", "snapshotPreference": ["zfs"] },
        "workspace_path": "/work/app",
        "sandbox": { "profile": "strict", "mode": "static", "blacklist-paths": ["/srv/secrets"] },
        "delivery": { "mode": "branch", "targetBranch": "release" },
        "sub_session_launch": {},
        "fleet": { "requiredHosts": ["linux-1"], "optionalHosts": ["mac-1"] },
        "requires": [{ "feature": "gpu.cuda" }],
        "fromSnapshot": "snap-1",
    });
    let variants: [Value; 4] = [
        full,
        // A snapshot preference alone still names the workspace request.
        json!({ "workspace": { "snapshotPreference": ["zfs"] } }),
        // A fleet object naming no host is carried as it is.
        json!({ "fleet": {} }),
        json!({ "fleet": { "mode": "multiOs" } }),
    ];
    for extra in variants {
        let launch = inline_request(extra.clone());
        assert_eq!(rebuilt(&launch), launch, "{extra}");
    }
    // Negative control: the minimal request rebuilds as itself too.
    let minimal = inline_request(json!({}));
    assert_eq!(rebuilt(&minimal), minimal);
}

/// A profile's `metadata-commits` delivery is what the REST task API does when
/// a request names no delivery ("unset is the `metadata-commits` default"),
/// so the rebuilt request names none; a target branch with it is refused, as
/// it applies to `pr` and `branch` delivery only.
///
/// Kills `normalize.rs` match guard `delivery.target_branch.is_none()` →
/// `false` in `launch_request`.
#[test]
fn test_normalize_metadata_commits_delivery_is_the_rest_default() {
    let input = normalize_create_task_request(&inline_request(json!({})), Tenancy::SingleTenant)
        .expect("normalizes")
        .input;
    let profile = |delivery: Value| -> ExecutionProfileBody {
        serde_json::from_value(json!({
            "agents": [{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }],
            "delivery": delivery,
        }))
        .expect("a profile body")
    };
    let request = launch_request(&profile(json!({ "mode": "metadata-commits" })), &input)
        .expect("the default delivery launches");
    assert_eq!(request.delivery, None);

    let refused = launch_request(
        &profile(json!({ "mode": "metadata-commits", "target-branch": "main" })),
        &input,
    )
    .expect_err("a target branch needs a forge delivery");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].field, "delivery.target-branch");
    assert_eq!(refused[0].code, DiagnosticCode::InvalidValue);
}
