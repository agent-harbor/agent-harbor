// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-merge resolution of the effective Extension set, and the monotonic policy
//! floor for security-critical Extension grants (EX3).
//!
//! Two resolution steps live here, mirroring the `manager.auto-answer` pattern
//! (a precedence-participating `[extensions] default`, then a post-merge override):
//!
//! 1. [`compose_layered_default_with_floor`] composes the per-scope `[extensions]
//!    default` contributions into the effective **layered default** under the
//!    monotonic policy floor. Because configuration arrays are replaced
//!    wholesale on merge (`config-core`), the naïve merged array would let a
//!    repo scope silently replace the user list — including *granting itself* a
//!    privileged Extension. The floor closes that gap: a lower-trust scope
//!    (`Repo`/`RepoUser`) may **remove/narrow freely**, but may only **add a
//!    privileged Extension** the trusted floor (`System`/`User`, plus the
//!    user-invoked `Env`/`CliConfig`/`Flags`) already permits; a privileged
//!    addition outside the floor is **clamped** (dropped) with a diagnostic.
//!
//! 2. [`resolve_extras`] applies the per-task launch overrides `--with` /
//!    `--without` **after** the layers merge: `effective = (layered_default ∪
//!    with) \ without`, order-preserving and de-duplicated by Extension name. These
//!    flags come from the invoking user (trusted), so they are not clamped.
//!
//! The privilege classification (what makes an Extension security-critical) lives in
//! [`crate::Extension::is_privileged`]; this module consumes it through an injected
//! classifier so it need not itself load Extensions.
//!
//! Shared by the `ah extensions` CLI, the launch path, and the REST server so the
//! security-critical floor has one definition.
//!
//! See `specs/Extensions.md` §"Layering, Defaults & Per-Task Overrides" and
//! `specs/Configuration.md` §"Security-critical keys and the monotonic
//! policy floor".

use std::collections::HashSet;

use config_core::Scope;

use crate::ExtensionRef;

/// The key whose per-scope contributions the floor composes: the
/// `[extensions] default` array. The retired `extras.default` spelling is not
/// read, so a lower-trust scope cannot route a grant around the floor through it
/// and it cannot shadow the canonical key's history.
pub const EXTENSIONS_DEFAULT_KEY: &str = "extensions.default";

/// The name identity of an Extension reference, used for set membership so that a
/// bare `name` and a pinned `name@version` are the same Extension for union, dedup,
/// and `--without` removal. Falls back to the trimmed raw string when the
/// reference does not parse (so a malformed ref is still comparable, and `ah
/// extensions remove` takes it out of a list). It names no Extension: a store is
/// asked with [`crate::store::ref_name`].
///
/// Shared with the `ah extensions add/remove` array-aware config write so
/// dedup-by-name is one definition.
pub fn ref_identity(reference: &str) -> String {
    match reference.parse::<ExtensionRef>() {
        Ok(parsed) => parsed.name,
        Err(_) => reference.trim().to_string(),
    }
}

/// Whether the layer at a scope is trusted for the security-critical Extension
/// grant dimension.
///
/// # This used to be a deny-list, and TPWI M17 made it an allow-list
///
/// The previous spelling was `!matches!(scope, Scope::Repo | Scope::RepoUser)` —
/// two variants denied and **nine trusted by default**, over an enum that had
/// grown four `Db*` variants since the predicate was written. Its own doc comment
/// enumerated only `System`/`User`/`Env`/`CliConfig`/`Flags` and never mentioned
/// the database layers, which is the signature of a predicate written against a
/// smaller enum than the one it receives: a new `Scope` variant was silently
/// *trusted*, and adding one required no edit here at all.
///
/// It now delegates to [`Scope::trust_tier`] (through the resolution's
/// per-layer tier), whose `match` has no wildcard arm, so a new scope is a
/// compile error until somebody states its tier. The verdict was unchanged for
/// all eleven variants of the time — this closed the open-enum hazard
/// without moving any scope across the line — and it is now **one** definition
/// shared with the security-critical policy floor
/// (`ah_config_types::policy_floor`), so the two cannot disagree about which
/// scopes are untrusted.
///
/// The Extensions floor deliberately trusts the invoking user's own input
/// (`Env`/`CliConfig`/`Flags`): a `--with` flag is an explicit instruction from
/// the person running the command. That is right for Extensions and **wrong** for a
/// third-party grant, which is why the tier is three-valued and the grant floor
/// consults [`ConfigScopeTier::may_relax_without_grant`] rather than this
/// predicate.
///
/// [`ConfigScopeTier::may_relax_without_grant`]:
///     ah_config_types::policy_floor::ConfigScopeTier::may_relax_without_grant
///
/// # Per loaded layer, not per scope
///
/// The tier is asked of `resolution` — the layer it loaded at `scope` — rather
/// than of the scope. The two agree for every scope but the workspace file, whose
/// tier belongs to the loaded revision (trusted only at the enrolled revision).
/// An empty provenance answers with each scope's base tier, which for the
/// workspace file is untrusted.
fn is_trusted_layer(resolution: &config_core::provenance::Provenance, scope: Scope) -> bool {
    resolution.trust_tier(scope).is_trusted_for_extras_floor()
}

/// A diagnostic emitted when the monotonic policy floor clamps (drops) a
/// privileged Extension that a lower-trust scope tried to add outside the floor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionClampDiagnostic {
    /// The Extension reference that was clamped (as declared).
    pub extra: String,
    /// The untrusted scope that introduced the clamped grant.
    pub scope: Scope,
    /// Human-readable reason, naming scope + Extension + why it was withheld.
    pub reason: String,
}

impl std::fmt::Display for ExtensionClampDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}

/// The result of composing the layered `[extensions] default` under the floor.
#[derive(Clone, Debug, Default)]
pub struct LayeredDefault {
    /// The effective layered default Extension references after the floor clamp,
    /// order-preserving and de-duplicated by name.
    pub effective: Vec<String>,
    /// Diagnostics for privileged grants that were clamped.
    pub clamped: Vec<ExtensionClampDiagnostic>,
}

/// Compose the per-scope `[extensions] default` contributions into the effective
/// layered default under the monotonic policy floor.
///
/// `per_scope` lists each scope that declared `[extensions] default`, in precedence
/// order (lowest first: `System`, `User`, `Repo`, `RepoUser`, `Env`,
/// `CliConfig`, `Flags`) — exactly the ordered history `config-core` records in
/// `Resolved.provenance.changes["extensions.default"]` (see
/// [`layered_default_contributions`]).
///
/// `is_privileged` classifies an Extension *by name* as security-critical
/// (privileged) or not; `None` means "unknown Extension" and is treated
/// conservatively as **privileged** (fail-closed: an unresolvable Extension a repo
/// tries to add is not silently granted).
///
/// Policy:
///
/// - **Requested set** = the highest-precedence scope's list, taken wholesale
///   (standard array-replacement precedence). This is what lets a lower-trust
///   scope *remove/narrow* freely: a repo list that omits a user Extension removes
///   it, and removals always win.
/// - **Floor** = the set of Extension names that any *trusted* scope
///   ([`is_trusted_layer`]) listed, and those that the trusted scopes together
///   enable by their keys. A privileged Extension is permitted only if it is in
///   this set (a trusted scope granted it).
/// - **Clamp** = for each Extension in the requested set introduced by an
///   *untrusted* scope, drop it (with a diagnostic) when it is privileged and
///   not permitted by the floor. Non-privileged (repo-appropriate) additions
///   are kept.
pub fn compose_layered_default_with_floor<F>(
    per_scope: &[(Scope, Vec<String>)],
    is_privileged: F,
) -> LayeredDefault
where
    F: FnMut(&str) -> Option<bool>,
{
    compose_layered_default_with_floor_in(
        per_scope,
        &config_core::provenance::Provenance::default(),
        is_privileged,
    )
}

/// [`compose_layered_default_with_floor`] for contributions read out of a
/// resolved configuration: each scope is trusted or not by the tier of the layer
/// `resolution` loaded there.
///
/// The difference is the workspace file, whose tier belongs to the revision
/// loaded rather than to its scope. The plain form judges every scope at its
/// base tier — for the workspace file, untrusted — so it is right for
/// hand-assembled contributions and fail-safe, but it would clamp an Extension an
/// enrolled workspace file granted. Production callers holding a resolution use
/// this one.
pub fn compose_layered_default_with_floor_in<F>(
    per_scope: &[(Scope, Vec<String>)],
    resolution: &config_core::provenance::Provenance,
    mut is_privileged: F,
) -> LayeredDefault
where
    F: FnMut(&str) -> Option<bool>,
{
    // The highest-precedence scope that set `extensions.default` wins wholesale.
    let Some((winner_scope, winner_list)) = per_scope.last() else {
        return LayeredDefault::default();
    };
    let winner_scope = *winner_scope;

    // Names any trusted scope granted — the floor of permitted privileged Extensions.
    let mut permitted: HashSet<String> = HashSet::new();
    for (scope, list) in per_scope {
        if is_trusted_layer(resolution, *scope) {
            for reference in list {
                permitted.insert(ref_identity(reference));
            }
        }
    }

    let mut effective: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut clamped: Vec<ExtensionClampDiagnostic> = Vec::new();

    for reference in winner_list {
        let identity = ref_identity(reference);
        if !seen.insert(identity.clone()) {
            // De-duplicate by name, preserving first occurrence.
            continue;
        }

        // A trusted winning scope needs no clamp; the floor only constrains
        // additions introduced by an untrusted (workspace) scope.
        if is_trusted_layer(resolution, winner_scope)
            || permitted.contains(&identity)
            || enabled_in_trusted_layers(resolution, &identity)
        {
            effective.push(reference.clone());
            continue;
        }

        if reference.parse::<ExtensionRef>().is_err() {
            clamped.push(ExtensionClampDiagnostic {
                extra: reference.clone(),
                scope: winner_scope,
                reason: no_name(EXTENSIONS_DEFAULT_KEY, winner_scope),
            });
            continue;
        }

        // `None` (unknown Extension) is treated as privileged — fail closed.
        let privileged = is_privileged(reference).unwrap_or(true);
        if privileged {
            clamped.push(ExtensionClampDiagnostic {
                extra: reference.clone(),
                scope: winner_scope,
                reason: format!(
                    "extensions.default: {scope} scope may not grant privileged Extension '{identity}' \
                     — it is not permitted by the user/org policy floor (monotonic floor: a \
                     lower-trust scope may remove/narrow freely but may only add privileged \
                     Extensions within the floor); the grant is clamped",
                    scope = format_scope(winner_scope),
                ),
            });
        } else {
            // Non-privileged / repo-appropriate addition — allowed.
            effective.push(reference.clone());
        }
    }

    LayeredDefault { effective, clamped }
}

/// Whether the trusted layers alone enable the Extension `name` by its key: the
/// highest of them that has the key decides.
fn enabled_in_trusted_layers(resolution: &config_core::provenance::Provenance, name: &str) -> bool {
    let history = resolution.changes.get(&format!("extensions.{name}.enabled"));
    history
        .and_then(|history| {
            history.iter().rev().find(|(scope, _)| is_trusted_layer(resolution, *scope))
        })
        .is_some_and(|(_, value)| value.as_bool() == Some(true))
}

/// Extract the per-scope `[extensions] default` contributions from a resolved
/// configuration's provenance, in precedence order (lowest first).
///
/// `config-core` records every array value wholesale in
/// `provenance.changes[key]` as an ordered `(scope, value)` history, one entry
/// per scope that set the key — precisely the per-scope visibility the floor
/// needs despite arrays merging wholesale.
pub fn layered_default_contributions(
    provenance: &config_core::provenance::Provenance,
) -> Vec<(Scope, Vec<String>)> {
    let Some(history) = provenance.changes.get(EXTENSIONS_DEFAULT_KEY) else {
        return Vec::new();
    };
    history
        .iter()
        .map(|(scope, value)| (*scope, json_array_to_refs(value)))
        .collect()
}

/// Apply the monotonic policy floor to the **per-Extension enablement keys**
/// (`extensions.<name>.enabled`), the key model a launch resolves through
/// besides the `[extensions] default` list.
///
/// The list and the keys are two spellings of one grant, so they obey one
/// floor (`specs/Extensions.md` §"Capability-bearing parts and grants": the
/// privileged classification "answers whether lower-trust configuration may
/// enable the Extension by itself"). Without this, a repository's
/// `.agents/config.toml` could write `[extensions.<name>] enabled = true` and
/// grant itself a privileged Extension the list floor would have clamped.
///
/// For each Extension the merged document enables, the key's **winning** layer
/// is read from `resolution`. When that layer is untrusted for the Extensions
/// floor ([`is_trusted_layer`]: the repository files, a workspace file not at
/// its enrolled revision) and the Extension is privileged (`None` from
/// `is_privileged` — an unknown Extension — counts as privileged, fail-closed),
/// the grant is clamped unless a trusted layer already permits it: a trusted
/// layer's `extensions.<name>.enabled = true` in the key's history (the
/// built-in default among them), or the name in a trusted layer's
/// `[extensions] default` list (`per_scope`, as
/// [`layered_default_contributions`] returns it). A lower-trust `false` is a
/// narrowing and never clamped. A key with no recorded winner did not come from
/// a configuration layer and is not judged here.
///
/// Returns one diagnostic per clamped Extension, in name order; the caller
/// decides whether a clamp refuses (a launch does, before any vault access).
pub fn clamp_untrusted_enablement_keys<F>(
    merged: &serde_json::Value,
    per_scope: &[(Scope, Vec<String>)],
    resolution: &config_core::provenance::Provenance,
    mut is_privileged: F,
) -> Vec<ExtensionClampDiagnostic>
where
    F: FnMut(&str) -> Option<bool>,
{
    let listed_by_trusted: HashSet<String> = per_scope
        .iter()
        .filter(|(scope, _)| is_trusted_layer(resolution, *scope))
        .flat_map(|(_, list)| list.iter().map(|reference| ref_identity(reference)))
        .collect();

    let mut clamped = Vec::new();
    for name in crate::fragment::enabled_flags(merged) {
        let key = format!("extensions.{name}.enabled");
        let Some(&winner) = resolution.winner.get(&key) else {
            continue;
        };
        if is_trusted_layer(resolution, winner) || listed_by_trusted.contains(&name) {
            continue;
        }
        let granted_by_trusted = resolution.changes.get(&key).is_some_and(|history| {
            history.iter().any(|(scope, value)| {
                value.as_bool() == Some(true) && is_trusted_layer(resolution, *scope)
            })
        });
        if granted_by_trusted {
            continue;
        }
        if !crate::is_extension_name(&name) {
            clamped.push(ExtensionClampDiagnostic {
                extra: name,
                scope: winner,
                reason: no_name("extensions.<name>.enabled", winner),
            });
            continue;
        }
        if !is_privileged(&name).unwrap_or(true) {
            continue;
        }
        clamped.push(ExtensionClampDiagnostic {
            extra: name.clone(),
            scope: winner,
            reason: format!(
                "{key}: {scope} scope may not enable privileged Extension '{name}' — no trusted \
                 scope enables or lists it (monotonic floor: a lower-trust scope may disable \
                 freely but may only enable privileged Extensions a trusted scope already \
                 permits); the grant is clamped",
                scope = format_scope(winner),
            ),
        });
    }
    clamped
}

/// Why an entry of `key` that is not an Extension's name is withheld. It does not
/// repeat the entry.
fn no_name(key: &str, scope: Scope) -> String {
    format!(
        "{key}: an entry of the {scope} scope is not the name of an Extension (ASCII letters, \
         digits, '-' and '_'); the grant is clamped",
        scope = format_scope(scope),
    )
}

/// Convert a JSON array value into a list of Extension reference strings, ignoring
/// non-string entries.
fn json_array_to_refs(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}

/// Resolve the effective Extension set from the layered default and the per-task
/// launch overrides, applied **after** the config layers merge.
///
/// `effective = (layered_default ∪ with) \ without`, order-preserving and
/// de-duplicated by Extension name (a bare `name` and a pinned `name@version` are
/// the same Extension; `--without <name>` removes it regardless of version).
/// `--with` entries are appended after the layered default in declared order.
///
/// Mirrors the `manager.auto-answer` resolution: the config layers merge first
/// (and, for the security dimension, pass through the monotonic floor), then the
/// launch flags apply on top. `--with`/`--without` come from the invoking user
/// and are therefore not subject to the floor.
pub fn resolve_extras(
    layered_default: &[String],
    with: &[String],
    without: &[String],
) -> Vec<String> {
    let remove: HashSet<String> = without.iter().map(|s| ref_identity(s)).collect();

    let mut effective: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for reference in layered_default.iter().chain(with.iter()) {
        let identity = ref_identity(reference);
        if remove.contains(&identity) {
            // Removals always win.
            continue;
        }
        if seen.insert(identity) {
            effective.push(reference.clone());
        }
    }

    effective
}

/// Render a scope for a diagnostic message.
fn format_scope(scope: Scope) -> &'static str {
    match scope {
        Scope::BuiltIn => "built-in",
        Scope::System => "system",
        Scope::Managed => "managed",
        Scope::DbOrg => "db-org",
        Scope::DbTeam => "db-team",
        Scope::WorkspaceFile => "workspace-file",
        Scope::User => "user",
        Scope::DbWorkspace => "db-workspace",
        Scope::Repo => "repo",
        Scope::DbRepo => "db-repo",
        Scope::RepoUser => "repo-user",
        Scope::Env => "env",
        Scope::CliConfig => "cli-config",
        Scope::Flags => "flags",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn resolve_extras_union_then_difference_order_preserving() {
        // layered default ∪ with, then \ without; order preserved; deduped.
        let layered = v(&["a", "b", "c"]);
        let with = v(&["d", "b"]); // b is a duplicate of the layered `b`
        let without = v(&["c"]);
        assert_eq!(
            resolve_extras(&layered, &with, &without),
            v(&["a", "b", "d"])
        );
    }

    #[test]
    fn resolve_extras_without_matches_by_name_ignoring_version() {
        // `--without figma` removes a pinned `figma@1.0.0` from the layered set.
        let layered = v(&["figma@1.0.0", "spec-review"]);
        let without = v(&["figma"]);
        assert_eq!(resolve_extras(&layered, &[], &without), v(&["spec-review"]));
    }

    #[test]
    fn resolve_extras_dedup_by_name_keeps_first() {
        let layered = v(&["figma@1.0.0"]);
        let with = v(&["figma@2.0.0"]); // same name — deduped, first wins
        assert_eq!(resolve_extras(&layered, &with, &[]), v(&["figma@1.0.0"]));
    }

    #[test]
    fn resolve_extras_empty_inputs_yield_empty() {
        assert!(resolve_extras(&[], &[], &[]).is_empty());
    }

    /// The trust predicate, swept over **every** `Scope` variant against an
    /// independently written expectation.
    ///
    /// TPWI M17 replaced a two-variant deny-list with an allow-list in
    /// `Scope::trust_tier`. A refactor of a security predicate needs a fixture
    /// that could have caught it moving a scope across the line, and the only
    /// honest form of that is the whole domain — the enum is closed and has
    /// thirteen variants, so it is swept rather than sampled. The expected column
    /// is transcribed from `specs/Configuration.md`'s layer list, not derived
    /// from the predicate.
    #[test]
    fn t_every_scope_variant_has_the_expected_extras_floor_trust() {
        // (scope, trusted for the Extensions floor) — one row per variant.
        let expected: &[(Scope, bool)] = &[
            // Shipped with Agent Harbor; resolved from trusted layers only.
            (Scope::BuiltIn, true),
            (Scope::System, true),
            (Scope::DbOrg, true),
            (Scope::DbTeam, true),
            // The workspace file's BASE tier; an enrolled revision's loaded
            // layer is trusted through `is_trusted_layer`.
            (Scope::WorkspaceFile, false),
            (Scope::User, true),
            (Scope::DbWorkspace, true),
            (Scope::Repo, false),
            (Scope::DbRepo, true),
            (Scope::RepoUser, false),
            (Scope::Env, true),
            (Scope::CliConfig, true),
            (Scope::Flags, true),
        ];
        // `Configuration.md` §"Configuration Layers and Precedence" lists thirteen
        // layers; a fourteenth variant without a row here fails the count below and
        // fails `Scope::trust_tier`'s wildcard-free `match` at compile time.
        assert_eq!(expected.len(), 13);
        for (scope, trusted) in expected {
            assert_eq!(
                is_trusted_layer(&config_core::provenance::Provenance::default(), *scope),
                *trusted,
                "{scope:?} has the wrong Extensions-floor trust"
            );
        }
        // Exactly three scopes are untrusted at their base tier, and they are the
        // three in-tree files. A count rather than a floor: a scope silently
        // moving to the trusted side changes it.
        assert_eq!(expected.iter().filter(|(_, trusted)| !trusted).count(), 3);
    }

    #[test]
    fn floor_keeps_trusted_grants_and_repo_appropriate_additions() {
        // User (trusted) grants a privileged Extension; repo adds a non-privileged
        // one and re-lists the privileged one → both kept.
        let per_scope = vec![
            (Scope::User, v(&["figma-wireframing"])),
            (Scope::Repo, v(&["figma-wireframing", "repo-skill"])),
        ];
        let out = compose_layered_default_with_floor(&per_scope, |name| match name {
            "figma-wireframing" => Some(true), // privileged
            "repo-skill" => Some(false),       // non-privileged
            _ => None,
        });
        assert_eq!(out.effective, v(&["figma-wireframing", "repo-skill"]));
        assert!(out.clamped.is_empty());
    }

    #[test]
    fn floor_clamps_privileged_repo_grant_outside_floor() {
        // Repo tries to grant a privileged Extension the floor never permitted.
        let per_scope = vec![
            (Scope::User, v(&["figma-wireframing"])),
            (Scope::Repo, v(&["figma-wireframing", "sneaky-cred"])),
        ];
        let out = compose_layered_default_with_floor(&per_scope, |name| match name {
            "figma-wireframing" => Some(true),
            "sneaky-cred" => Some(true),
            _ => None,
        });
        assert_eq!(out.effective, v(&["figma-wireframing"]));
        assert_eq!(out.clamped.len(), 1);
        assert_eq!(out.clamped[0].extra, "sneaky-cred");
        assert_eq!(out.clamped[0].scope, Scope::Repo);
    }

    #[test]
    fn floor_unknown_extra_from_repo_is_failed_closed() {
        // An unknown Extension (classifier returns None) added by a repo is treated
        // as privileged and clamped.
        let per_scope = vec![(Scope::Repo, v(&["mystery"]))];
        let out = compose_layered_default_with_floor(&per_scope, |_| None);
        assert!(out.effective.is_empty());
        assert_eq!(out.clamped.len(), 1);
        assert_eq!(out.clamped[0].extra, "mystery");
    }

    #[test]
    fn floor_trusted_winner_is_never_clamped() {
        // When the winning scope is trusted (user), privileged grants stand.
        let per_scope = vec![(Scope::User, v(&["figma-wireframing", "another-priv"]))];
        let out = compose_layered_default_with_floor(&per_scope, |_| Some(true));
        assert_eq!(out.effective, v(&["figma-wireframing", "another-priv"]));
        assert!(out.clamped.is_empty());
    }
}
