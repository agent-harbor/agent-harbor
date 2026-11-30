// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX16 launch fail-safe: a disabled `affects_sessions = true` Extension is EXCLUDED
//! from the launch effective set — nothing is materialized or injected — and the
//! exclusion is reported with its remediation, mirroring the EX4 no-partial-injection
//! posture.
//!
//! Drives the SAME shared launch-path resolver the CLI runs
//! (`ah_extensions::resolve_enablement`, which `crates/ah-extras/src/enablement.rs`
//! documents as the one definition the CLI, the launch path, and the REST server
//! share) over a merged `extensions` fragment produced by the EX16 removal → disabled
//! transition (org sets + pins `disabled`, retaining `enabled`), then threads the
//! resulting per-task session set through the CLI's real per-role launch glue
//! (`ah_cli::role_extensions::resolve_launch_role_extensions`) to prove the disabled Extension
//! is not injected via the role fan-out either.

use std::collections::BTreeMap;

use ah_cli::role_extensions::{
    collect_role_extensions, resolve_launch_role_extensions, review_agents_from_json,
    session_loop_roles_from_json,
};
use ah_extensions::enablement::{ExtensionFacts, resolve_enablement};
use ah_extensions::fragment::{ExtensionsFragment, FRAGMENT_NAME};
use ah_extensions::{
    Extension, InMemoryEntitlementSource, RemovalRemediation, apply_removed_disabled,
};
use config_core::paths::Paths;
use config_core::{InjectedLayer, Scope, load_all_with_injected};
use tempfile::TempDir;

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn empty_paths(dir: &TempDir) -> Paths {
    Paths {
        system: dir.path().join("system.toml"),
        user: dir.path().join("user.toml"),
        repo: Some(dir.path().join("repo.toml")),
        repo_user: Some(dir.path().join("repo.user.toml")),
        cli_config: None,
    }
}

#[test]
fn verify_disabled_session_extra_not_injected() {
    const DISABLED: &str = "figma-bridge";
    const LIVE: &str = "repo-stats";

    // A real session-affecting manifest for the classifier (skills → affects_sessions).
    fn skill(name: &str) -> Extension {
        Extension::from_str(&format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a skill extra\"\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ))
        .unwrap()
    }
    let disabled_extra = skill(DISABLED);
    let live_extra = skill(LIVE);
    assert!(disabled_extra.manifest.affects_sessions());

    // ── The org fragment after an EX16 removal → disabled transition ─────────
    // The org had both Extensions enabled; an admin removed `figma-bridge`, which set +
    // pinned `disabled` (with remediation) while retaining the enabling key.
    let mut org = ExtensionsFragment::new();
    org.set_enabled(DISABLED, true).set_enabled(LIVE, true);
    let (mut document, mut enforced) = org.into_parts();
    apply_removed_disabled(
        &mut document,
        &mut enforced,
        DISABLED,
        &RemovalRemediation {
            reason: Some("removed from the offered catalog".to_string()),
            remediation: Some("Contact your admin.".to_string()),
            remediation_file: Some(format!("ah-db://acme|team-a/{DISABLED}")),
            markdown: Some("## Removed\nInstall the replacement Extension.".to_string()),
        },
    );
    let org_layer =
        InjectedLayer::with_fragment_and_pins(Scope::DbOrg, document, FRAGMENT_NAME, enforced);

    // A higher-precedence repo layer tries to re-enable the removed Extension — the org
    // pin must keep it disabled through the merge (no resurrection).
    let mut repo = ExtensionsFragment::new();
    repo.set_enabled(DISABLED, true);
    let repo_layer = repo.into_injected_layer(Scope::DbRepo);

    let dir = TempDir::new().unwrap();
    let paths = empty_paths(&dir);
    let resolved = load_all_with_injected(&paths, None, &[org_layer, repo_layer]).unwrap();
    // The pin held during the merge.
    assert_eq!(resolved.json["extensions"][DISABLED]["disabled"], true);

    // ── Resolve the launch effective set via the shared resolver ────────────
    let classify = |name: &str| -> Option<ExtensionFacts> {
        match name {
            DISABLED => Some(ExtensionFacts::from_manifest(&disabled_extra.manifest)),
            LIVE => Some(ExtensionFacts::from_manifest(&live_extra.manifest)),
            _ => None,
        }
    };
    let out = resolve_enablement(
        &resolved.json,
        &[],
        &[],
        classify,
        &InMemoryEntitlementSource::new(),
        Some("acme"),
    );

    // The disabled Extension is NOT in the launch effective (session) set — nothing to
    // materialize or inject — while the live Extension survives.
    assert_eq!(out.session_extras, v(&[LIVE]));
    assert!(!out.session_extras.iter().any(|n| n == DISABLED));
    assert!(out.workspace_extras.is_empty());

    // The exclusion is reported WITH its remediation (the `remediation-file`
    // markdown, since a remediation file is set).
    assert_eq!(out.disabled.len(), 1);
    assert_eq!(out.disabled[0].name, DISABLED);
    assert_eq!(
        out.disabled[0].remediation.as_deref(),
        Some("## Removed\nInstall the replacement Extension.")
    );
    assert_eq!(
        out.disabled[0].state.reason.as_deref(),
        Some("removed from the offered catalog")
    );

    // ── The role fan-out cannot re-inject the disabled Extension either ─────────
    // The per-task session set feeding the CLI role launch glue is the resolver's
    // effective session set (which already excludes the disabled Extension).
    let config_json = serde_json::json!({
        "roles": { "planning": { "extras": [LIVE] } },
    });
    let session_loop_roles = session_loop_roles_from_json(&config_json);
    let review_agents = review_agents_from_json(&config_json);
    let roles = collect_role_extensions(&session_loop_roles, &review_agents, &[], &[]).unwrap();

    let role_facts = |name: &str| classify(name);
    let per_role: BTreeMap<_, _> =
        resolve_launch_role_extensions(&roles, &out.session_extras, role_facts);
    for (role, resolved_role) in &per_role {
        assert!(
            !resolved_role.effective.iter().any(|n| n == DISABLED),
            "role '{role}' must not inject the disabled Extension: {:?}",
            resolved_role.effective
        );
    }
    // The live Extension still attaches to the role (the launch is not broken).
    assert!(per_role["planning"].effective.iter().any(|n| n == LIVE));
}
