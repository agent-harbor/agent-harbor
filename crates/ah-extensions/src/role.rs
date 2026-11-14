// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX14 — Per-Role / Sub-Agent Extras.** A ROLE — a review role
//! (`[[review_agents]]`) or a session-loop sub-agent (planning / implementation
//! / reviewer / …) — carries its own Extra set, unioned with and overridable
//! against the task's session-affecting Extras.
//!
//! A role's effective set is
//!
//! ```text
//! UNION(task session-affecting set, role set) \ role.without
//! ```
//!
//! where the *task session-affecting set* is the EX12
//! [`ResolvedEnablement::session_extras`](crate::enablement::ResolvedEnablement::session_extras)
//! partition, the *role set* is the role's own `extras ∪ with`, and `without`
//! removes from that union (removals always win). Resolution reuses the EX12
//! override helper [`resolve_extras`](crate::floor::resolve_extras), so the
//! union/override/dedup semantics are exactly the per-task ones.
//!
//! **Eligibility gate (EX10).** Only `affects_sessions = true` Extras are
//! eligible per-role: a `[[ui_plugins]]`-only Extra named for a role has no role
//! to attach to and is a **reported error** ([`RoleIneligibleExtra`]), never
//! silently dropped. The task set needs no re-check — the EX12 resolver already
//! partitioned session-affecting Extras into `session_extras`.
//!
//! This lives in `ah_extras` so the CLI launch path and the REST server share one
//! definition of per-role resolution, exactly as the per-task resolver does.
//!
//! See `specs/Extras.md` §"Per-Role & Sub-Agent Extras",
//! `specs/Configuration.md` §"`[extensions]` Section" (review-role Extra
//! sets), and the EX14 milestone in `milestones/Extras.milestones.org`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::enablement::ExtraFacts;
use crate::floor::{ref_identity, resolve_extras};
use crate::options::parse_with_selector;

/// The per-role Extra fields shared by a `[[review_agents]]` entry and the
/// general session-loop role config: the role's own base Extra set (`extras`)
/// plus per-role `with` / `without` overrides.
///
/// Each field is a list of `name[@version]` references. `extras` is the role's
/// declared base set; `with` unions additional Extras onto it; `without` removes
/// from the resulting union (removals always win). All three carry only
/// **session-affecting** (`affects_sessions = true`) Extras — a
/// `[[ui_plugins]]`-only Extra named here is rejected by the eligibility gate.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleExtras {
    /// The role's own base Extra set (`name[@version]` references).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<String>,
    /// Extras unioned onto the role's base set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
    /// Extras removed from the role's union (removals always win).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
}

impl RoleExtras {
    /// The role's additions = `extras ∪ with`, order-preserving and de-duplicated
    /// by Extra name (`extras` first, then `with`). This is the "role set" that is
    /// unioned onto the task's session-affecting set.
    pub fn additions(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for reference in self.extras.iter().chain(self.with.iter()) {
            if seen.insert(ref_identity(reference)) {
                out.push(reference.clone());
            }
        }
        out
    }

    /// The role's removals (`without`) — Extras stripped from the union.
    pub fn removals(&self) -> &[String] {
        &self.without
    }

    /// Whether this role declares no Extra additions or removals at all.
    pub fn is_empty(&self) -> bool {
        self.extras.is_empty() && self.with.is_empty() && self.without.is_empty()
    }
}

/// A `[[review_agents]]` entry — a repository-specific review role. EX14 extends
/// the pre-existing prompt + model + blocking + trigger surface with the per-role
/// Extra fields (`extras` / `with` / `without`, flattened via [`RoleExtras`]) so a
/// reviewer runs with its own Extras.
///
/// Only the Extra fields are load-bearing for EX14 resolution; the review-harness
/// fields (`model`, `blocking`, `prompt_file`, `trigger`) are carried so the same
/// struct models a full `.agents/config.toml` `[[review_agents]]` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAgent {
    /// The review role's stable name (the `<role>` a `--role-with` selection or a
    /// per-role config keys under).
    pub name: String,

    /// The model the reviewer runs on (pre-existing review-harness field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Whether the reviewer is blocking (pre-existing review-harness field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<bool>,

    /// The reviewer prompt file (pre-existing review-harness field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<String>,

    /// The reviewer trigger predicate (pre-existing review-harness field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,

    /// **EX14** — the reviewer's own Extra set (`extras` / `with` / `without`),
    /// flattened onto the entry so they read as top-level `[[review_agents]]`
    /// fields.
    #[serde(flatten)]
    pub role_extras: RoleExtras,
}

/// An Extra named for a role that is INELIGIBLE because it is not
/// `affects_sessions = true` — a `[[ui_plugins]]`-only Extra is a
/// workspace-surface-only Extra with no role to attach to (EX14 eligibility gate,
/// reusing the EX10 `affects_sessions()` classification). Reported, never
/// silently dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleIneligibleExtra {
    /// The role the ineligible Extra was named for.
    pub role: String,
    /// The ineligible Extra reference, as named.
    pub extra: String,
    /// Human-readable reason naming the role + Extra + why it is ineligible.
    pub reason: String,
}

impl std::fmt::Display for RoleIneligibleExtra {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}

/// The resolved per-role effective Extra set (EX14): the role's effective Extras
/// plus any ineligible (non-`affects_sessions`) Extras rejected by the gate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedRoleExtras {
    /// The role name.
    pub role: String,
    /// The role's effective Extra set: `UNION(task session set, eligible role
    /// set) \ role.without`, order-preserving and de-duplicated by name.
    pub effective: Vec<String>,
    /// Extras named for the role that were rejected by the eligibility gate
    /// (not `affects_sessions = true`).
    pub ineligible: Vec<RoleIneligibleExtra>,
}

/// Resolve a role's effective Extra set from the task's session-affecting set and
/// the role's own additions/removals (EX14).
///
/// - `role` names the role (a review role or a session-loop sub-agent).
/// - `task_session_extras` is the EX12 session partition
///   ([`ResolvedEnablement::session_extras`](crate::enablement::ResolvedEnablement::session_extras)).
/// - `role_additions` is the role set (`extras ∪ with`, see
///   [`RoleExtras::additions`]).
/// - `role_removals` is the role's `without`.
/// - `facts` classifies an Extra *by name* into its [`ExtraFacts`]; `None`
///   (unknown manifest) is treated conservatively as session-affecting, matching
///   the EX12 resolver, so an unresolvable name is not spuriously rejected.
///
/// Each addition is first passed through the eligibility gate: a non-`affects_sessions`
/// Extra is rejected into [`ResolvedRoleExtras::ineligible`] and excluded from the
/// union. The surviving additions are unioned onto the task set and the role's
/// `without` removed via [`resolve_extras`], giving
/// `UNION(task set, eligible role set) \ role.without`.
pub fn resolve_role_extras<C>(
    role: &str,
    task_session_extras: &[String],
    role_additions: &[String],
    role_removals: &[String],
    mut facts: C,
) -> ResolvedRoleExtras
where
    C: FnMut(&str) -> Option<ExtraFacts>,
{
    let mut eligible: Vec<String> = Vec::new();
    let mut ineligible: Vec<RoleIneligibleExtra> = Vec::new();

    for reference in role_additions {
        let name = ref_identity(reference);
        // Only `affects_sessions = true` Extras are eligible per-role. An unknown
        // manifest (`None`) is treated conservatively as session-affecting.
        let affects_sessions = facts(&name).map(|f| f.affects_sessions).unwrap_or(true);
        if affects_sessions {
            eligible.push(reference.clone());
        } else {
            ineligible.push(RoleIneligibleExtra {
                role: role.to_string(),
                extra: reference.clone(),
                reason: format!(
                    "role '{role}': Extra '{reference}' is a workspace-surface-only \
                     ([[ui_plugins]]) Extra (affects_sessions = false) and is not eligible \
                     per-role — only session-affecting Extras attach to a role"
                ),
            });
        }
    }

    // UNION(task session set, eligible role set) \ role.without — the same
    // order-preserving, dedup-by-name union/override the per-task resolver uses.
    let effective = resolve_extras(task_session_extras, &eligible, role_removals);

    ResolvedRoleExtras {
        role: role.to_string(),
        effective,
        ineligible,
    }
}

/// The general **session-loop role config** in a merged configuration document:
/// the top-level `[roles.<role>]` table mapping a session-loop sub-agent name
/// (planning / implementation / reviewer / …) to its [`RoleExtras`] set. It
/// lives outside `[extensions]` (the per-Extension enablement namespace),
/// matching `specs/Configuration.md`. A malformed table yields an empty map
/// rather than failing the launch.
pub fn session_loop_roles_from_json(
    json: &serde_json::Value,
) -> std::collections::BTreeMap<String, RoleExtras> {
    json.get("roles")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// The `[[review_agents]]` entries (with their EX14 `extras`/`with`/`without`
/// fields) in a merged configuration document. A malformed array yields an
/// empty list rather than failing the launch.
pub fn review_agents_from_json(json: &serde_json::Value) -> Vec<ReviewAgent> {
    json.get("review_agents")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Every role's configured Extension set in a merged configuration document:
/// `[roles.<role>]`, with each `[[review_agents]]` entry's set added under its
/// name (a review role is just another role by name).
///
/// The CLI adds its launch-time `--role-with` / `--role-without` selections on
/// top; the server and prompt assembly use the configuration alone. One
/// definition, so a role's set cannot differ between the launch that
/// materializes its Extensions and the assembly that writes its prompt.
pub fn configured_role_extras(
    json: &serde_json::Value,
) -> std::collections::BTreeMap<String, RoleExtras> {
    let mut roles = session_loop_roles_from_json(json);
    for reviewer in review_agents_from_json(json) {
        if reviewer.role_extras.is_empty() {
            continue;
        }
        let entry = roles.entry(reviewer.name.clone()).or_default();
        entry.extras.extend(reviewer.role_extras.extras.iter().cloned());
        entry.with.extend(reviewer.role_extras.with.iter().cloned());
        entry.without.extend(reviewer.role_extras.without.iter().cloned());
    }
    roles
}

/// Parse a `--role-with ROLE:EXTRA[:KEY=VALUE[,KEY=VALUE…]]` CLI selection into
/// the role name and the reference (the inline per-task option overrides are
/// parsed and discarded here — set resolution consumes references only; option
/// threading rides the same EX13/EX12 follow-up as `--with`).
///
/// The role name is everything before the FIRST `:`; the remainder is a
/// [`parse_with_selector`] `EXTRA[:key=value]` selector.
pub fn parse_role_with(input: &str) -> Result<(String, String), String> {
    let (role, rest) = input.split_once(':').ok_or_else(|| {
        format!("invalid --role-with selector '{input}': expected ROLE:EXTRA[:key=value]")
    })?;
    let role = role.trim();
    if role.is_empty() {
        return Err(format!(
            "invalid --role-with selector '{input}': empty role name"
        ));
    }
    let selector = parse_with_selector(rest)?;
    Ok((role.to_string(), selector.reference))
}

/// Parse a `--role-without ROLE:EXTRA` CLI selection into the role name and the
/// bare Extra name to remove from that role's union.
pub fn parse_role_without(input: &str) -> Result<(String, String), String> {
    let (role, extra) = input
        .split_once(':')
        .ok_or_else(|| format!("invalid --role-without selector '{input}': expected ROLE:EXTRA"))?;
    let role = role.trim();
    let extra = extra.trim();
    if role.is_empty() {
        return Err(format!(
            "invalid --role-without selector '{input}': empty role name"
        ));
    }
    if extra.is_empty() {
        return Err(format!(
            "invalid --role-without selector '{input}': empty Extra name"
        ));
    }
    Ok((role.to_string(), extra.to_string()))
}

/// Extension role fields alias for `RoleExtras`.
pub type RoleExtensions = RoleExtras;
/// Role ineligible extension alias for `RoleIneligibleExtra`.
pub type RoleIneligibleExtension = RoleIneligibleExtra;
/// Resolved role extensions alias for `ResolvedRoleExtras`.
pub type ResolvedRoleExtensions = ResolvedRoleExtras;
/// Resolve role extensions alias for `resolve_role_extras`.
pub use resolve_role_extras as resolve_role_extensions;

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn session(_name: &str) -> Option<ExtraFacts> {
        Some(ExtraFacts {
            affects_sessions: true,
            paid_sku: None,
        })
    }

    #[test]
    fn role_effective_is_union_minus_without() {
        // UNION(task set, role set) \ without, order-preserving.
        let task = v(&["figma", "legacy-linter"]);
        let additions = v(&["schema-lint", "spec-review"]);
        let without = v(&["legacy-linter"]);
        let out = resolve_role_extras("reviewer", &task, &additions, &without, session);
        assert_eq!(out.effective, v(&["figma", "schema-lint", "spec-review"]));
        assert!(out.ineligible.is_empty());
    }

    #[test]
    fn ui_only_extra_named_for_role_is_rejected() {
        let task = v(&["figma"]);
        let additions = v(&["stats-panel"]);
        let out = resolve_role_extras("reviewer", &task, &additions, &[], |name| {
            Some(ExtraFacts {
                affects_sessions: name != "stats-panel",
                paid_sku: None,
            })
        });
        // The UI-only Extra never materializes for the role and is reported.
        assert_eq!(out.effective, v(&["figma"]));
        assert_eq!(out.ineligible.len(), 1);
        assert_eq!(out.ineligible[0].extra, "stats-panel");
        assert_eq!(out.ineligible[0].role, "reviewer");
    }

    #[test]
    fn role_extras_additions_dedup_by_name() {
        let role = RoleExtras {
            extras: v(&["a@1.0.0", "b"]),
            with: v(&["a@2.0.0", "c"]), // a is a dup by name — first wins
            without: v(&["b"]),
        };
        assert_eq!(role.additions(), v(&["a@1.0.0", "b", "c"]));
        assert_eq!(role.removals(), &v(&["b"])[..]);
    }

    #[test]
    fn parse_role_selectors() {
        assert_eq!(
            parse_role_with("reviewer:spec-review").unwrap(),
            ("reviewer".to_string(), "spec-review".to_string())
        );
        assert_eq!(
            parse_role_with("planning:repo-stats@1.2.0:window=30d").unwrap(),
            ("planning".to_string(), "repo-stats@1.2.0".to_string())
        );
        assert_eq!(
            parse_role_without("reviewer:legacy-linter").unwrap(),
            ("reviewer".to_string(), "legacy-linter".to_string())
        );
        assert!(parse_role_with("no-colon").is_err());
        assert!(parse_role_without(":x").is_err());
        assert!(parse_role_without("r:").is_err());
    }
}
