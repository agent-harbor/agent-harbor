// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX14 verification: per-role Extensions selected via the CLI/REST surface at launch
//! attach to the named session-loop role (planning / implementation / reviewer)
//! and to `[[review_agents]]` roles, unioned/overridden against the task's
//! session-affecting set, with only eligible (`affects_sessions = true`) Extensions
//! materializing for the role.
//!
//! Drives the SAME launch-path glue the CLI runs (`ah_cli::role_extensions`): it reads
//! the session-loop role config (`[roles.<role>]`) and `[[review_agents]]` out of
//! a merged config document, folds in the launch `--role-with` / `--role-without`
//! selections, and resolves each role against the task session set via the shared
//! `ah_extensions` resolver — asserting the real union / override / eligibility
//! behavior (nothing stubbed).

use std::collections::BTreeMap;

use ah_cli::role_extensions::{
    collect_role_extensions, resolve_launch_role_extensions, review_agents_from_json,
    session_loop_roles_from_json,
};
use ah_extensions::Extension;
use ah_extensions::enablement::ExtensionFacts;

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A classifier over real Extension manifests: skills/MCP/credentials →
/// `affects_sessions = true`; a `[[ui_plugins]]`-only manifest → `false` (the
/// EX10 derivation), so the eligibility gate reflects the real rule.
fn classifier() -> impl Fn(&str) -> Option<ExtensionFacts> {
    fn skill(name: &str) -> Extension {
        Extension::from_str(&format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a skill extra\"\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ))
        .unwrap()
    }
    let repo_stats = skill("repo-stats");
    let spec_review = skill("spec-review");
    let schema_lint = skill("schema-lint");
    let figma = skill("figma");
    let legacy = skill("legacy-linter");
    // A pure [[ui_plugins]]-only manifest → affects_sessions = false.
    let stats_panel = Extension::from_str(
        "name = \"stats-panel\"\nversion = \"1.0.0\"\ndescription = \"workspace surface only\"\n\
         [[ui_plugins]]\npath = \"ui/stats-panel\"\n",
    )
    .unwrap();
    assert!(!stats_panel.manifest.affects_sessions());

    move |name: &str| match name {
        "repo-stats" => Some(ExtensionFacts::from_manifest(&repo_stats.manifest)),
        "spec-review" => Some(ExtensionFacts::from_manifest(&spec_review.manifest)),
        "schema-lint" => Some(ExtensionFacts::from_manifest(&schema_lint.manifest)),
        "figma" => Some(ExtensionFacts::from_manifest(&figma.manifest)),
        "legacy-linter" => Some(ExtensionFacts::from_manifest(&legacy.manifest)),
        "stats-panel" => Some(ExtensionFacts::from_manifest(&stats_panel.manifest)),
        _ => None,
    }
}

#[test]
fn verify_session_loop_role_extensions_resolve_at_launch() {
    // The merged configuration: a general session-loop role config (`[roles.*]`,
    // OUTSIDE `[extensions]`) plus a `[[review_agents]]` entry carrying its own Extensions.
    let config_toml = r#"
[roles.planning]
extensions = ["repo-stats"]

[roles.reviewer]
with = ["spec-review", "stats-panel"]
without = ["figma"]

[[review_agents]]
name = "migrations"
model = "sonnet"
blocking = true
extensions = ["schema-lint"]
"#;
    let config_json: serde_json::Value =
        toml::from_str(config_toml).expect("config with [roles.*] + [[review_agents]] parses");

    let session_loop_roles = session_loop_roles_from_json(&config_json);
    let review_agents = review_agents_from_json(&config_json);
    assert!(session_loop_roles.contains_key("planning"));
    assert!(session_loop_roles.contains_key("reviewer"));
    assert_eq!(review_agents.len(), 1);
    assert_eq!(review_agents[0].name, "migrations");

    // The launch-time CLI selections: `--role-with planning:legacy-linter`,
    // `--role-with implementation:repo-stats` (a CLI-only role), mirroring the REST
    // `extensions.roles.<role>.with` selection.
    let cli_role_with = v(&["planning:legacy-linter", "implementation:repo-stats"]);
    let cli_role_without: Vec<String> = Vec::new();

    let roles = collect_role_extensions(
        &session_loop_roles,
        &review_agents,
        &cli_role_with,
        &cli_role_without,
    )
    .expect("role selections are well-formed");

    // The task's session-affecting Extension set (the EX12 session partition).
    let task_session = v(&["figma", "legacy-linter"]);

    let resolved: BTreeMap<_, _> =
        resolve_launch_role_extensions(&roles, &task_session, classifier());

    // Every role attaches: the three named session-loop roles + the review role.
    for role in ["planning", "reviewer", "implementation", "migrations"] {
        assert!(resolved.contains_key(role), "role '{role}' must resolve");
    }

    // planning: UNION(task, {repo-stats} ∪ CLI {legacy-linter}) — dedup keeps one
    // legacy-linter — with nothing removed.
    assert_eq!(
        resolved["planning"].effective,
        v(&["figma", "legacy-linter", "repo-stats"])
    );
    assert!(resolved["planning"].ineligible.is_empty());

    // reviewer: the UI-only `stats-panel` is REJECTED (only session-affecting
    // Extensions attach), `spec-review` is added, and the role's `without = ["figma"]`
    // removes the task Extension from the union.
    assert_eq!(
        resolved["reviewer"].effective,
        v(&["legacy-linter", "spec-review"])
    );
    assert!(!resolved["reviewer"].effective.iter().any(|n| n == "figma"));
    assert!(!resolved["reviewer"].effective.iter().any(|n| n == "stats-panel"));
    assert_eq!(resolved["reviewer"].ineligible.len(), 1);
    assert_eq!(resolved["reviewer"].ineligible[0].extra, "stats-panel");

    // implementation: a CLI-only role attaches its `--role-with repo-stats`.
    assert_eq!(
        resolved["implementation"].effective,
        v(&["figma", "legacy-linter", "repo-stats"])
    );

    // migrations (review role): its `[[review_agents]]` `extras = ["schema-lint"]`
    // unions onto the task set.
    assert_eq!(
        resolved["migrations"].effective,
        v(&["figma", "legacy-linter", "schema-lint"])
    );
    assert!(resolved["migrations"].ineligible.is_empty());
}
