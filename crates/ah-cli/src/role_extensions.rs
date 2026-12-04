// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX14 — Per-Role / Sub-Agent Extensions at launch.** The launch-path glue that
//! folds the config-declared per-role Extension sets (the session-loop role config +
//! the `[[review_agents]]` entries) together with the launch-time CLI
//! `--role-with` / `--role-without` selections, then resolves each role's
//! effective set against the task's session-affecting Extensions via the shared
//! [`ah_extensions::role`] resolver.
//!
//! The heavy lifting (the union/override/eligibility rule) lives in `ah_extensions`
//! so the CLI, the launch path, and the REST server share ONE definition — this
//! module only assembles the inputs from the CLI/config surface, exactly as
//! [`crate::extensions_resolve`] re-exports the per-task floor.
//!
//! See `specs/CLI.md` (`--role-with` / `--role-without`),
//! `specs/Configuration.md` §"`[extensions]` Section", and the EX14 milestone
//! in `milestones/Extensions.milestones.org`.

use std::collections::BTreeMap;

use ah_extensions::enablement::ExtensionFacts;
pub use ah_extensions::role::{
    ResolvedRoleExtensions, ReviewAgent, RoleExtensions, RoleIneligibleExtension,
    resolve_role_extensions,
};
use ah_extensions::role::{parse_role_with, parse_role_without};

pub use ah_extensions::role::{review_agents_from_json, session_loop_roles_from_json};

/// Merge the config-declared per-role Extension sets with the launch-time CLI
/// `--role-with` / `--role-without` selections into one map `role → RoleExtensions`.
///
/// Precedence of contributions to a role's set:
///
/// 1. `session_loop_roles` — the general per-role config for the session-loop
///    sub-agents (planning / implementation / reviewer / …), keyed by role name.
/// 2. `review_agents` — each `[[review_agents]]` entry contributes its own Extension
///    set under its `name` (a review role is just another role by name).
/// 3. `cli_role_with` — each `ROLE:EXTRA[:key=value]` selection appends the
///    reference to that role's `with` (unioned onto the role set at resolve time).
/// 4. `cli_role_without` — each `ROLE:EXTRA` selection appends to that role's
///    `without` (removed from the role's union at resolve time).
///
/// A malformed CLI selection is a reported error, never silently dropped.
pub fn collect_role_extensions(
    session_loop_roles: &BTreeMap<String, RoleExtensions>,
    review_agents: &[ReviewAgent],
    cli_role_with: &[String],
    cli_role_without: &[String],
) -> Result<BTreeMap<String, RoleExtensions>, String> {
    let mut roles: BTreeMap<String, RoleExtensions> = session_loop_roles.clone();

    // A `[[review_agents]]` entry contributes its Extension set under its role name.
    for reviewer in review_agents {
        if reviewer.role_extensions.is_empty() {
            continue;
        }
        let entry = roles.entry(reviewer.name.clone()).or_default();
        entry.extensions.extend(reviewer.role_extensions.extensions.iter().cloned());
        entry.with.extend(reviewer.role_extensions.with.iter().cloned());
        entry.without.extend(reviewer.role_extensions.without.iter().cloned());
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

/// Resolve every role's effective Extension set against the task's session-affecting
/// set (the EX12 session partition), returning a map `role → ResolvedRoleExtensions`.
///
/// Each role's effective set is `UNION(task session-affecting set, role set)`
/// minus the role's `without`, with any non-`affects_sessions` Extension named for
/// the role rejected into [`ResolvedRoleExtensions::ineligible`]. `facts` classifies
/// an Extension by name (its EX10 `affects_sessions` + EX9 SKU).
pub fn resolve_launch_role_extensions<F>(
    roles: &BTreeMap<String, RoleExtensions>,
    task_session_extras: &[String],
    facts: F,
) -> BTreeMap<String, ResolvedRoleExtensions>
where
    F: Fn(&str) -> Option<ExtensionFacts>,
{
    roles
        .iter()
        .map(|(role, role_extensions)| {
            let resolved = resolve_role_extensions(
                role,
                task_session_extras,
                &role_extensions.additions(),
                role_extensions.removals(),
                &facts,
            );
            (role.clone(), resolved)
        })
        .collect()
}
