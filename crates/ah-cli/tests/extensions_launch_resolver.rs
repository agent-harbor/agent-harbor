// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX12/EX13/EX14 LIVE launch wiring: the `ah` CLI local launch path resolves the
//! effective Extension set through the EX12 enablement resolver
//! (`ah_extensions::resolve_enablement`, surfaced on the launch seam as
//! `ah_cli::agent::extensions_launch::resolve_launch_enablement`) — OFF the EX3
//! `[extensions] default` array/floor model — and threads the per-task option map
//! (EX13) and per-role sets (EX14) into the materialized artifacts.
//!
//! This drives the REAL rewired launch functions end-to-end against a real Extension
//! store, asserting REAL materialized output on disk (not just the resolver
//! return value):
//!
//! (a) the launch effective set = the resolver's `session_extras` over a merged
//!     `extensions` fragment (not the floor array);
//! (b) a per-task `--with name:key=value` option reaches the materialized skill
//!     artifact (the `${options.<key>}` substitution is present);
//! (c) a per-role `--role-with` set materializes for that role under its own
//!     role-scoped root; and
//! (d) a disabled `affects_sessions = true` Extension is excluded from the launch set
//!     — nothing materialized for it (the EX16 fail-safe on the live path).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use ah_agents::traits::AgentLaunchConfig;
use ah_cli::agent::extensions_launch::{
    DirExtensionStore, build_launch_option_overrides, materialize_and_apply_with_options,
    materialize_role_extensions, resolve_launch_enablement,
};
use ah_cli::agent::extensions_remote::{
    build_remote_extras_bundle_with_options, materialize_bundle_into,
};
use ah_cli::role_extensions::{
    collect_role_extensions, resolve_launch_role_extensions, review_agents_from_json,
    session_loop_roles_from_json,
};
use ah_domain_types::AgentSoftware;
use ah_extensions::enablement::ExtensionFacts;
use ah_extensions::{InMemoryEntitlementSource, RevocationList, load_extension};

/// A Claude build the translator's capability facet verifies for skills.
const VERSION: &str = "Claude Code 2.1.137";

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Write a skills-only Extension into `store/<name>/` whose SKILL.md interpolates the
/// Extension's `window` option via `${options.window}` (default `7d`).
fn write_optionful_skill(store: &Path, name: &str) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("extra.toml"),
        format!(
            r#"name = "{name}"
version = "1.0.0"
description = "test skill extra {name}"

[[skills]]
path = "SKILL.md"

[[options]]
key = "window"
type = "string"
default = "7d"
"#
        ),
    )
    .unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\nStats window is ${{options.window}}.\n"),
    )
    .unwrap();
}

/// Write a plain skills-only Extension (no options) into `store/<name>/`.
fn write_plain_skill(store: &Path, name: &str) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("extra.toml"),
        format!(
            r#"name = "{name}"
version = "1.0.0"
description = "test skill extra {name}"

[[skills]]
path = "SKILL.md"
"#
        ),
    )
    .unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\n---\n# {name}\n\nA plain skill.\n"),
    )
    .unwrap();
}

fn read_skill(root: &Path, skill: &str) -> String {
    fs::read_to_string(root.join(".claude").join("skills").join(skill).join("SKILL.md"))
        .unwrap_or_else(|e| panic!("materialized SKILL.md for '{skill}' under {root:?}: {e}"))
}

#[test]
fn verify_live_launch_uses_enablement_resolver_with_options_and_roles() {
    let temp = tempfile::TempDir::new().unwrap();
    let store_root = temp.path().join("store");
    fs::create_dir_all(&store_root).unwrap();

    const LIVE: &str = "repo-stats";
    const ROLE_ADD: &str = "spec-review";
    const DISABLED: &str = "figma-bridge";

    write_optionful_skill(&store_root, LIVE);
    write_plain_skill(&store_root, ROLE_ADD);
    write_plain_skill(&store_root, DISABLED);

    // A merged `extensions` fragment (EX11 key model): all three enabled, plus the
    // admin removal → disabled fail-safe on `figma-bridge` (retains `enabled`,
    // adds `disabled = true` + remediation). This is the fragment the LIVE
    // resolver reads — NOT an EX3 `[extensions] default` array.
    let merged = serde_json::json!({
        "extensions": {
            LIVE: { "enabled": true, "options": { "window": "90d" } },
            ROLE_ADD: { "enabled": true },
            DISABLED: {
                "enabled": true,
                "disabled": true,
                "remediation": "Contact your admin.",
            },
        }
    });

    let store = DirExtensionStore::new(vec![store_root.clone()]);
    let revocations = RevocationList::empty();
    let entitlement = InMemoryEntitlementSource::new();

    // A per-task option override rides the `--with` selector: `window=30d` beats
    // the stored `90d` for this one task (EX13 override layering).
    let with = v(&["repo-stats:window=30d"]);

    // ── LIVE resolution off the floor: the EX12 enablement resolver ──────────
    let launch = resolve_launch_enablement(
        &merged,
        &[], // no file `[extensions] default` array — the key model IS the source
        &config_core::provenance::Provenance::default(),
        &with,
        &[],
        &store,
        &revocations,
        &entitlement,
        Some("acme"),
        &|scope| scope.policy_tag().to_string(),
    )
    .expect("live enablement resolution succeeds");

    // (a) The launch effective set is the resolver's session partition.
    assert_eq!(
        launch.enablement.session_extras,
        v(&[LIVE, ROLE_ADD]),
        "the launch effective set is the EX12 resolver output over the merged fragment"
    );
    let resolved_refs: Vec<String> = launch.resolved.iter().map(|r| r.reference.clone()).collect();
    assert_eq!(resolved_refs, v(&[LIVE, ROLE_ADD]));

    // (d) The disabled Extension is excluded from the launch set and reported with its
    // remediation — nothing will be materialized for it.
    assert!(
        !launch.enablement.session_extras.iter().any(|n| n == DISABLED),
        "the disabled Extension must not be in the launch set"
    );
    assert!(
        !launch.resolved.iter().any(|r| r.reference == DISABLED),
        "the disabled Extension must not be loaded for materialization"
    );
    assert_eq!(launch.enablement.disabled.len(), 1);
    assert_eq!(launch.enablement.disabled[0].name, DISABLED);
    assert_eq!(
        launch.enablement.disabled[0].remediation.as_deref(),
        Some("Contact your admin.")
    );

    // ── (b) The per-task option reaches the materialized skill artifact ──────
    let overrides = build_launch_option_overrides(&launch.merged, &launch.resolved, &with);
    assert_eq!(
        overrides.get(LIVE).and_then(|m| m.get("window")).map(String::as_str),
        Some("30d"),
        "the per-task --with override wins over the stored scope value"
    );

    let task_root: PathBuf = temp.path().join("task-home");
    let mut config = AgentLaunchConfig::new(&task_root);
    let materialized = materialize_and_apply_with_options(
        &launch.resolved,
        AgentSoftware::Claude,
        VERSION,
        &task_root,
        &mut config,
        &overrides,
    )
    .expect("materialize the task effective set with option overrides");
    assert!(
        materialized.unsupported.is_empty(),
        "skills are supported for Claude"
    );

    let live_skill = read_skill(&task_root, LIVE);
    assert!(
        live_skill.contains("Stats window is 30d."),
        "the per-task option value must reach the materialized skill artifact; got: {live_skill:?}"
    );
    assert!(
        !live_skill.contains("${options.window}") && !live_skill.contains("90d"),
        "the option placeholder is interpolated (not the stored 90d, not left raw): {live_skill:?}"
    );
    // The disabled Extension materialized NOTHING.
    assert!(
        !task_root.join(".claude").join("skills").join(DISABLED).exists(),
        "the disabled Extension must not materialize any artifact"
    );

    // ── (c) A per-role `--role-with` set materializes for that role ──────────
    // Drive the REAL CLI role glue: `--role-with reviewer:spec-review` attaches
    // `spec-review` to the `reviewer` role on top of the task session set.
    let config_json = serde_json::json!({ "roles": {} });
    let session_loop_roles = session_loop_roles_from_json(&config_json);
    let review_agents = review_agents_from_json(&config_json);
    let roles = collect_role_extensions(
        &session_loop_roles,
        &review_agents,
        &v(&["reviewer:spec-review"]),
        &[],
    )
    .expect("role selection is well-formed");

    let facts = |name: &str| -> Option<ExtensionFacts> {
        let dir = store.extra_dir(name)?;
        let extra = load_extension(&dir).ok()?;
        Some(ExtensionFacts::from_manifest(&extra.manifest))
    };
    let per_role: BTreeMap<_, _> =
        resolve_launch_role_extensions(&roles, &launch.enablement.session_extras, facts);

    // reviewer's effective set = UNION(task {repo-stats, spec-review}, {spec-review}).
    let reviewer = &per_role["reviewer"];
    assert_eq!(reviewer.effective, v(&[LIVE, ROLE_ADD]));
    assert!(reviewer.ineligible.is_empty());

    let role_materialized = materialize_role_extensions(
        "reviewer",
        &reviewer.effective,
        &store,
        AgentSoftware::Claude,
        VERSION,
        &overrides,
        &task_root,
    )
    .expect("materialize the reviewer role effective set");

    // The role materialized under its OWN role-scoped root, distinct from the task
    // root, carrying BOTH the task set and the role addition.
    let role_root = task_root.join(".ah").join("roles").join("reviewer");
    assert_eq!(role_materialized.root, role_root);
    let role_add_skill = read_skill(&role_root, ROLE_ADD);
    assert!(
        role_add_skill.contains(&format!("# {ROLE_ADD}")),
        "the per-role Extension materialized its skill under the role root"
    );
    // The role's copy of `repo-stats` also carries the interpolated option.
    let role_live_skill = read_skill(&role_root, LIVE);
    assert!(
        role_live_skill.contains("Stats window is 30d."),
        "the option map threads into the role materialization too: {role_live_skill:?}"
    );
    assert!(
        role_materialized.artifacts.len() >= 2,
        "the role materialized both effective Extensions: {:?}",
        role_materialized.artifacts
    );
}

/// EX12/EX13 REMOTE-executor mirror of
/// [`verify_live_launch_uses_enablement_resolver_with_options_and_roles`]: the
/// REMOTE delivery bundle threads the SAME resolved per-task option map the local
/// seam builds, so `${options.<key>}` reaches the artifacts materialized on the
/// remote executor too — not just the manifest default.
///
/// Drives the real remote path end-to-end: real store → live enablement resolve →
/// the same `build_launch_option_overrides` map → `build_remote_extras_bundle_with_options`
/// → real gzip-tar bundle → `materialize_bundle_into` a temp "remote" HOME, and
/// asserts the delivered SKILL.md carries the interpolated per-task option value
/// (`30d`), not the stored scope value (`90d`) and not the raw placeholder.
#[test]
fn verify_remote_bundle_threads_options() {
    let temp = tempfile::TempDir::new().unwrap();
    let store_root = temp.path().join("store");
    fs::create_dir_all(&store_root).unwrap();

    const LIVE: &str = "repo-stats";
    write_optionful_skill(&store_root, LIVE);

    // The merged `extensions` fragment: enabled, with a stored scope option `90d`.
    let merged = serde_json::json!({
        "extensions": {
            LIVE: { "enabled": true, "options": { "window": "90d" } },
        }
    });

    let store = DirExtensionStore::new(vec![store_root.clone()]);
    let revocations = RevocationList::empty();
    let entitlement = InMemoryEntitlementSource::new();

    // The per-task `--with` option override beats the stored `90d`.
    let with = v(&["repo-stats:window=30d"]);

    // LIVE resolution — the exact same seam the local path uses.
    let launch = resolve_launch_enablement(
        &merged,
        &[],
        &config_core::provenance::Provenance::default(),
        &with,
        &[],
        &store,
        &revocations,
        &entitlement,
        Some("acme"),
        &|scope| scope.policy_tag().to_string(),
    )
    .expect("live enablement resolution succeeds");
    assert_eq!(launch.enablement.session_extras, v(&[LIVE]));

    // The SAME option map the local seam threads into materialization.
    let overrides = build_launch_option_overrides(&launch.merged, &launch.resolved, &with);
    assert_eq!(
        overrides.get(LIVE).and_then(|m| m.get("window")).map(String::as_str),
        Some("30d"),
        "the per-task --with override wins over the stored scope value"
    );

    // Build the REMOTE delivery bundle threading that option map (the seam under test).
    let caps = AgentSoftware::Claude.extra_translation_capability();
    let bundle = build_remote_extras_bundle_with_options(
        &launch.resolved,
        AgentSoftware::Claude,
        caps.verified_version,
        &overrides,
    )
    .expect("remote bundle builds (fail-closed on error)")
    .expect("a skill Extension yields a non-empty delivery bundle");

    // Deliver: materialize the bundle into a temp "remote" HOME, exactly as the
    // in-executor hook does.
    let remote_home = temp.path().join("remote-home");
    let written = materialize_bundle_into(&bundle, &remote_home)
        .expect("bundle materializes into the remote HOME");
    assert!(
        !written.is_empty(),
        "the remote bundle wrote artifacts into the remote HOME"
    );

    // The delivered skill artifact carries the interpolated per-task option value.
    let live_skill = read_skill(&remote_home, LIVE);
    assert!(
        live_skill.contains("Stats window is 30d."),
        "the per-task option value must reach the artifact materialized on the remote \
         executor; got: {live_skill:?}"
    );
    assert!(
        !live_skill.contains("${options.window}") && !live_skill.contains("90d"),
        "the option placeholder is interpolated in the remote bundle (not the stored 90d, \
         not left raw): {live_skill:?}"
    );
}
