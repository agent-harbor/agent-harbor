// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX14 verification: a `[[review_agents]]` entry carries its own Extension set, and
//! the per-role resolver (`ah_extensions::resolve_role_extensions`) computes the
//! reviewer's effective set as `UNION(task session-affecting set, role set)` minus
//! the role's `without`, rejecting a non-`affects_sessions` Extension named for the
//! role.

use ah_extensions::Extension;
use ah_extensions::enablement::ExtensionFacts;
use ah_extensions::role::{ReviewAgent, resolve_role_extensions};
use serde::Deserialize;

/// The `.agents/config.toml` shape carrying the extended `[[review_agents]]`
/// entries (only the array is modeled here — the rest of the config is
/// irrelevant to per-role resolution).
#[derive(Debug, Deserialize)]
struct AgentsConfig {
    #[serde(default)]
    review_agents: Vec<ReviewAgent>,
}

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Build the classifier from real Extension manifests so `affects_sessions` reflects
/// the EX10 `affects_sessions()` derivation (skills/MCP/credentials/plugins →
/// `true`; `[[ui_plugins]]`-only → `false`).
fn classifier() -> impl Fn(&str) -> Option<ExtensionFacts> {
    // Session-affecting manifests (carry skills / MCP / credentials).
    let figma = Extension::from_str(
        r#"
name = "figma"
version = "1.0.0"
description = "figma mcp + pat"
[[mcp_servers]]
name = "figma"
type = "http"
url = "https://mcp.figma.com/mcp"
[[credentials]]
name = "figma-pat"
kind = "bearer_token"
inject_as = { env = "FIGMA_API_KEY" }
"#,
    )
    .unwrap();
    let legacy = Extension::from_str(
        r#"
name = "legacy-linter"
version = "1.0.0"
description = "a legacy lint skill"
[[skills]]
path = "skills/legacy.md"
"#,
    )
    .unwrap();
    let schema_lint = Extension::from_str(
        r#"
name = "schema-lint"
version = "1.0.0"
description = "migration schema lint skill"
[[skills]]
path = "skills/schema.md"
"#,
    )
    .unwrap();
    let spec_review = Extension::from_str(
        r#"
name = "spec-review"
version = "1.0.0"
description = "spec-review skill"
[[skills]]
path = "skills/spec.md"
"#,
    )
    .unwrap();
    // A pure [[ui_plugins]]-only manifest → affects_sessions = false.
    let stats_panel = Extension::from_str(
        r#"
name = "stats-panel"
version = "1.0.0"
description = "workspace surface only"
[[ui_plugins]]
path = "ui/stats-panel"
"#,
    )
    .unwrap();
    assert!(figma.manifest.affects_sessions());
    assert!(!stats_panel.manifest.affects_sessions());

    move |name: &str| match name {
        "figma" => Some(ExtensionFacts::from_manifest(&figma.manifest)),
        "legacy-linter" => Some(ExtensionFacts::from_manifest(&legacy.manifest)),
        "schema-lint" => Some(ExtensionFacts::from_manifest(&schema_lint.manifest)),
        "spec-review" => Some(ExtensionFacts::from_manifest(&spec_review.manifest)),
        "stats-panel" => Some(ExtensionFacts::from_manifest(&stats_panel.manifest)),
        _ => None,
    }
}

/// A `[[review_agents]]` entry with `extras` / `with` / `without` resolves the
/// reviewer's effective set as `UNION(task session-affecting set, role set)` minus
/// the role's `without`, and a non-`affects_sessions` Extension named for the role is
/// rejected (reported, never silently materialized).
#[test]
fn verify_review_agent_carries_own_extras() {
    // A review role declares its own Extensions: a base `extras` set, an added `with`
    // (one eligible, one UI-only/ineligible), and a `without` that removes a task
    // Extension from the union.
    let config: AgentsConfig = toml::from_str(
        r#"
[[review_agents]]
name = "migrations"
model = "sonnet"
blocking = true
prompt_file = ".agents/reviewers/migrations.md"
trigger = "path:migrations/**"
extensions = ["schema-lint"]
with = ["spec-review", "stats-panel"]
without = ["legacy-linter"]
"#,
    )
    .expect("[[review_agents]] with extensions/with/without parses");

    let reviewer = &config.review_agents[0];
    // The pre-existing review-harness fields still parse alongside the new Extension
    // fields.
    assert_eq!(reviewer.name, "migrations");
    assert_eq!(reviewer.model.as_deref(), Some("sonnet"));
    assert_eq!(reviewer.blocking, Some(true));

    // The role set = extensions ∪ with (dedup, order-preserving).
    assert_eq!(
        reviewer.role_extensions.additions(),
        v(&["schema-lint", "spec-review", "stats-panel"])
    );
    assert_eq!(
        reviewer.role_extensions.removals(),
        &v(&["legacy-linter"])[..]
    );

    // The task's session-affecting set (the EX12 session partition).
    let task_session = v(&["figma", "legacy-linter"]);

    let out = resolve_role_extensions(
        &reviewer.name,
        &task_session,
        &reviewer.role_extensions.additions(),
        reviewer.role_extensions.removals(),
        classifier(),
    );

    // Effective = UNION(task set, eligible role set) \ without:
    //   task: figma, legacy-linter
    //   + eligible role additions: schema-lint, spec-review (stats-panel rejected)
    //   \ without: legacy-linter
    assert_eq!(out.effective, v(&["figma", "schema-lint", "spec-review"]));
    assert_eq!(out.role, "migrations");

    // The role's own `without` removed the task Extension from the union.
    assert!(!out.effective.iter().any(|n| n == "legacy-linter"));

    // The `[[ui_plugins]]`-only Extension named for the role is REJECTED (reported,
    // not silently dropped) and never materializes for the role.
    assert!(!out.effective.iter().any(|n| n == "stats-panel"));
    assert_eq!(out.ineligible.len(), 1);
    assert_eq!(out.ineligible[0].extra, "stats-panel");
    assert_eq!(out.ineligible[0].role, "migrations");
    assert!(out.ineligible[0].reason.contains("affects_sessions = false"));
}
