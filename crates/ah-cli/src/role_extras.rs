// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX14 — Per-Role / Sub-Agent Extras at launch.** The launch-path glue that
//! folds the config-declared per-role Extra sets (the session-loop role config +
//! the `[[review_agents]]` entries) together with the launch-time CLI
//! `--role-with` / `--role-without` selections, then resolves each role's
//! effective set against the task's session-affecting Extras via the shared
//! [`ah_extras::role`] resolver.
//!
//! The heavy lifting (the union/override/eligibility rule) lives in `ah_extras`
//! so the CLI, the launch path, and the REST server share ONE definition — this
//! module only assembles the inputs from the CLI/config surface, exactly as
//! [`crate::extras_resolve`] re-exports the per-task floor.
//!
//! See `specs/Public/CLI.md` (`--role-with` / `--role-without`),
//! `specs/Public/Configuration.md` §"`[extras]` Section", and the EX14 milestone
//! in `specs/Public/Extras.milestones.org`.

use std::collections::BTreeMap;

use ah_extras::enablement::ExtraFacts;
pub use ah_extras::role::{
    ResolvedRoleExtras, ReviewAgent, RoleExtras, RoleIneligibleExtra, resolve_role_extras,
};
use ah_extras::role::{parse_role_with, parse_role_without};

/// Extract the general **session-loop role config** from a merged configuration
/// document: the top-level `[roles.<role>]` table mapping a session-loop
/// sub-agent name (planning / implementation / reviewer / …) to its
/// [`RoleExtras`] set. Lives OUTSIDE `[extras]` (which is the per-Extra
/// enablement fragment namespace), matching `specs/Public/Configuration.md`.
/// A malformed table yields an empty map rather than failing the launch.
pub fn session_loop_roles_from_json(json: &serde_json::Value) -> BTreeMap<String, RoleExtras> {
    json.get("roles")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Extract the `[[review_agents]]` entries (with their EX14 `extras`/`with`/`without`
/// fields) from a merged configuration document. A malformed array yields an
/// empty list rather than failing the launch.
pub fn review_agents_from_json(json: &serde_json::Value) -> Vec<ReviewAgent> {
    json.get("review_agents")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Merge the config-declared per-role Extra sets with the launch-time CLI
/// `--role-with` / `--role-without` selections into one map `role → RoleExtras`.
///
/// Precedence of contributions to a role's set:
///
/// 1. `session_loop_roles` — the general per-role config for the session-loop
///    sub-agents (planning / implementation / reviewer / …), keyed by role name.
/// 2. `review_agents` — each `[[review_agents]]` entry contributes its own Extra
///    set under its `name` (a review role is just another role by name).
/// 3. `cli_role_with` — each `ROLE:EXTRA[:key=value]` selection appends the
///    reference to that role's `with` (unioned onto the role set at resolve time).
/// 4. `cli_role_without` — each `ROLE:EXTRA` selection appends to that role's
///    `without` (removed from the role's union at resolve time).
///
/// A malformed CLI selection is a reported error, never silently dropped.
pub fn collect_role_extras(
    session_loop_roles: &BTreeMap<String, RoleExtras>,
    review_agents: &[ReviewAgent],
    cli_role_with: &[String],
    cli_role_without: &[String],
) -> Result<BTreeMap<String, RoleExtras>, String> {
    let mut roles: BTreeMap<String, RoleExtras> = session_loop_roles.clone();

    // A `[[review_agents]]` entry contributes its Extra set under its role name.
    for reviewer in review_agents {
        if reviewer.role_extras.is_empty() {
            continue;
        }
        let entry = roles.entry(reviewer.name.clone()).or_default();
        entry.extras.extend(reviewer.role_extras.extras.iter().cloned());
        entry.with.extend(reviewer.role_extras.with.iter().cloned());
        entry.without.extend(reviewer.role_extras.without.iter().cloned());
    }

    // Launch-time CLI additions/removals per role.
    for selection in cli_role_with {
        let (role, reference) = parse_role_with(selection)?;
        roles.entry(role).or_default().with.push(reference);
    }
    for selection in cli_role_without {
        let (role, extra) = parse_role_without(selection)?;
        roles.entry(role).or_default().without.push(extra);
    }

    Ok(roles)
}

/// Resolve every role's effective Extra set against the task's session-affecting
/// set (the EX12 session partition), returning a map `role → ResolvedRoleExtras`.
///
/// Each role's effective set is `UNION(task session-affecting set, role set)`
/// minus the role's `without`, with any non-`affects_sessions` Extra named for
/// the role rejected into [`ResolvedRoleExtras::ineligible`]. `facts` classifies
/// an Extra by name (its EX10 `affects_sessions` + EX9 SKU).
pub fn resolve_launch_role_extras<F>(
    roles: &BTreeMap<String, RoleExtras>,
    task_session_extras: &[String],
    facts: F,
) -> BTreeMap<String, ResolvedRoleExtras>
where
    F: Fn(&str) -> Option<ExtraFacts>,
{
    roles
        .iter()
        .map(|(role, role_extras)| {
            let resolved = resolve_role_extras(
                role,
                task_session_extras,
                &role_extras.additions(),
                role_extras.removals(),
                &facts,
            );
            (role.clone(), resolved)
        })
        .collect()
}
