// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX12 — Enablement Resolution.** The single, shared resolver that turns the
//! merged `extras` fragment (the general engine's output, with pins already
//! applied DURING the merge) plus the per-task/per-role `--with`/`--without`
//! overrides into the effective Extra set for a task — clamped by the paid-SKU
//! entitlement gate (EX9) and the admin disabled-state, and routed by the
//! manifest-derived `affects_sessions` classification (EX10).
//!
//! It lives in `ah_extras` so the CLI, the launch path, and the REST server share
//! one definition. The pipeline is (matching `specs/Extras.md`
//! §"Enablement Resolution"):
//!
//! 1. **Base set** = the merged `extras.<name>.enabled = true` keys
//!    ([`fragment::enabled_flags`](crate::fragment::enabled_flags)). Because the
//!    per-extra keys are namespace-disjoint, this is the UNION of every scope's
//!    enabled Extras **by construction** — there is no bespoke union-of-three
//!    pass. Pins on `extras.<name>.enabled` are honored here because they were
//!    applied while the general engine merged the layers (EX11): a pinned `false`
//!    is not in the base, a pinned `true` cannot be removed.
//! 2. **Overrides.** `--with` / `--without` (and their REST/per-role
//!    equivalents) apply on top of the merged base for the *session-affecting*
//!    partition, `--without` beating a simultaneous `--with`, mirroring the
//!    `manager.auto-answer` post-merge order (this reuses
//!    [`floor::resolve_extras`](crate::floor::resolve_extras)). A
//!    `[[ui_plugins]]`-only Extra is workspace-scoped and always-on, so per-task
//!    overrides do not touch it.
//! 3. **Clamps.** The base-plus-overrides set is clamped by (a) the paid-SKU
//!    entitlement gate ([`enforce_entitlement`](crate::entitlement::enforce_entitlement))
//!    and (b) the disabled-state: an Extra whose merged `extras.<name>.disabled`
//!    key is `true` is excluded and surfaced with its remediation
//!    (`extras.<name>.remediation-file` markdown when set, else the inline
//!    `extras.<name>.remediation` string). Grant enforcement is NOT a post-merge
//!    clamp — it is the pins applied during the merge in step 1.
//! 4. **Routing.** `affects_sessions = true` Extras resolve **per-task and
//!    per-role** ([`ResolvedEnablement::session_extras`]); `[[ui_plugins]]`-only
//!    (`affects_sessions = false`) Extras resolve **per-`(org, workspace)`** and
//!    are **always-on** for that workspace's surfaces
//!    ([`ResolvedEnablement::workspace_extras`]), never in a per-task set.
//!
//! There is no config-vs-database reconciliation here: a database repo `extras`
//! fragment sitting above the in-tree repo scope resolves by ordinary layer
//! precedence in the general merge, and the reform's db-repo-vs-in-tree
//! disagreement rides the standard [`config_core::ConflictRecord`] warning (CFG3).

use serde_json::Value as J;

use crate::entitlement::{EntitlementSource, enforce_entitlement};
use crate::floor::{ref_identity, resolve_extras};
use crate::fragment::{DisabledExtra, disabled_extras, enabled_flags};
use crate::schema::ExtraManifest;

/// The manifest-derived facts the resolver needs about one Extra: where it is
/// selectable (`affects_sessions`, EX10) and whether it is a paid Extra whose
/// `paid_sku` must clear the entitlement gate (EX9). Both are read off the Extra
/// manifest, never from configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraFacts {
    /// Whether the Extra affects agent sessions (steers per-task/per-role vs
    /// per-`(org, workspace)` routing).
    pub affects_sessions: bool,
    /// The platform entitlement SKU when the Extra is paid, else `None`.
    pub paid_sku: Option<String>,
}

impl ExtraFacts {
    /// Derive the resolver facts from a parsed Extra manifest: the EX10
    /// `affects_sessions` accessor and the EX9 `paid_sku`.
    pub fn from_manifest(manifest: &ExtraManifest) -> Self {
        Self {
            affects_sessions: manifest.affects_sessions(),
            paid_sku: manifest.paid_sku().map(str::to_string),
        }
    }
}

/// An Extra excluded from the effective set because its merged
/// `extras.<name>.disabled` key is `true` (the pinned admin fail-safe), carrying
/// the remediation to surface to the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisabledExclusion {
    /// The excluded Extra name.
    pub name: String,
    /// The remediation to surface: the `extras.<name>.remediation-file` rendered
    /// markdown when a remediation file is set, else the inline
    /// `extras.<name>.remediation` string.
    pub remediation: Option<String>,
    /// The full merged disabled/remediation state for the Extra.
    pub state: DisabledExtra,
}

/// An Extra refused by the paid-SKU entitlement gate (EX9): it declares a
/// `[pricing]` SKU the requesting org is not entitled to (or entitlement could
/// not be confirmed — fail-closed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntitlementRefusal {
    /// The refused Extra name.
    pub name: String,
    /// The SKU the Extra requires.
    pub sku: String,
    /// The fail-closed refusal reason (from [`enforce_entitlement`]).
    pub reason: String,
}

/// The resolved effective Extra set for a task, partitioned by classification and
/// carrying the clamp reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedEnablement {
    /// `affects_sessions = true` Extras, resolved **per-task and per-role** (the
    /// merged base with the `--with`/`--without` overrides applied), in
    /// resolution order.
    pub session_extras: Vec<String>,
    /// `[[ui_plugins]]`-only (`affects_sessions = false`) Extras, resolved
    /// **per-`(org, workspace)`** and always-on for the workspace's surfaces
    /// (per-task overrides do not apply), in name order.
    pub workspace_extras: Vec<String>,
    /// Extras excluded by the disabled-state clamp, with remediation.
    pub disabled: Vec<DisabledExclusion>,
    /// Paid Extras refused by the entitlement gate.
    pub entitlement_refused: Vec<EntitlementRefusal>,
}

/// The remediation to surface for a disabled Extra: the rendered
/// `remediation-file` markdown when a remediation file is set (falling back to
/// the inline string if the markdown is absent), else the inline
/// `extras.<name>.remediation` string (Enablement Resolution step 3b).
fn resolve_remediation(state: &DisabledExtra) -> Option<String> {
    if state.remediation_file.is_some() {
        state.markdown.clone().or_else(|| state.remediation.clone())
    } else {
        state.remediation.clone()
    }
}

/// Resolve the effective Extra set for a task from the merged configuration and
/// the per-task/per-role overrides.
///
/// - `merged` is the merged configuration document from
///   [`config_core::load_all_with_injected`] (the `extras` fragment across scopes
///   merged with the file layers, pins already applied).
/// - `with` / `without` are the per-task/per-role `--with` / `--without`
///   overrides. They apply to the **session-affecting** partition only;
///   `--without` beats a simultaneous `--with`.
/// - `facts` classifies an Extra *by name* into its [`ExtraFacts`]
///   (`affects_sessions` + paid SKU). `None` means the manifest is unavailable;
///   such an Extra is routed conservatively as session-affecting with no SKU.
/// - `entitlement` + `org` back the EX9 paid-SKU clamp. A free Extra (no SKU)
///   never consults the source; a paid Extra is refused fail-closed unless the
///   org is positively entitled.
///
/// See the module docs for the full pipeline.
pub fn resolve_enablement<C>(
    merged: &J,
    with: &[String],
    without: &[String],
    mut facts: C,
    entitlement: &dyn EntitlementSource,
    org: Option<&str>,
) -> ResolvedEnablement
where
    C: FnMut(&str) -> Option<ExtraFacts>,
{
    // Step 1: base = the merged `extras.<name>.enabled = true` keys (the UNION by
    // construction; pins were applied during the merge). `enabled_flags` yields a
    // deterministic (name-sorted) set — there is no cross-scope declared order for
    // namespace-disjoint per-extra keys.
    //
    // Partition the base by classification: session-affecting Extras take the
    // per-task/per-role overrides; `[[ui_plugins]]`-only Extras are workspace
    // always-on and untouched by per-task overrides (step 4 routing, applied to
    // the base up front so the overrides only ever move the session partition).
    let mut session_base: Vec<String> = Vec::new();
    let mut workspace_base: Vec<String> = Vec::new();
    for name in enabled_flags(merged) {
        // `None` (unknown manifest) is treated as session-affecting.
        let affects_sessions = facts(&name).map(|f| f.affects_sessions).unwrap_or(true);
        if affects_sessions {
            session_base.push(name);
        } else {
            workspace_base.push(name);
        }
    }

    // Step 2: apply the per-task/per-role overrides to the session partition
    // AFTER the merge (`--without` beats `--with`), mirroring `manager.auto-answer`.
    // A `--with` may name an Extra that is not in the base; it is classified below
    // and only kept if it is genuinely session-affecting (a per-task request can
    // never conjure a workspace-only surface).
    let session_candidates = resolve_extras(&session_base, with, without);

    let disabled_map = disabled_extras(merged);
    let mut out = ResolvedEnablement::default();

    // Route + clamp the session partition.
    for reference in session_candidates {
        let name = ref_identity(&reference);
        let extra_facts = facts(&name);
        // A `--with`-introduced Extra that is actually `[[ui_plugins]]`-only is
        // not a valid per-task addition (workspace surfaces are never per-task):
        // drop it rather than smuggle it into the workspace set.
        if matches!(&extra_facts, Some(f) if !f.affects_sessions) {
            continue;
        }
        if clamp_candidate(
            &name,
            extra_facts,
            &disabled_map,
            entitlement,
            org,
            &mut out,
        ) {
            out.session_extras.push(reference);
        }
    }

    // Route + clamp the workspace partition (always-on; no overrides).
    for name in workspace_base {
        let extra_facts = facts(&name);
        if clamp_candidate(
            &name,
            extra_facts,
            &disabled_map,
            entitlement,
            org,
            &mut out,
        ) {
            out.workspace_extras.push(name);
        }
    }

    out
}

/// Apply the step-3 clamps (disabled-state then entitlement) to one candidate.
/// Returns `true` when the candidate survives both clamps and should be routed
/// into its partition; records the exclusion/refusal and returns `false`
/// otherwise.
fn clamp_candidate(
    name: &str,
    extra_facts: Option<ExtraFacts>,
    disabled_map: &std::collections::BTreeMap<String, DisabledExtra>,
    entitlement: &dyn EntitlementSource,
    org: Option<&str>,
    out: &mut ResolvedEnablement,
) -> bool {
    // 3b: disabled-state clamp (the pinned admin fail-safe), surfaced with
    // remediation.
    if let Some(state) = disabled_map.get(name) {
        out.disabled.push(DisabledExclusion {
            name: name.to_string(),
            remediation: resolve_remediation(state),
            state: state.clone(),
        });
        return false;
    }

    // 3a: paid-SKU entitlement clamp (EX9). A free Extra (no SKU) is never
    // consulted; a paid Extra is refused fail-closed unless positively entitled.
    if let Some(sku) = extra_facts.and_then(|f| f.paid_sku) {
        if let Err(error) = enforce_entitlement(entitlement, org, name, &sku) {
            out.entitlement_refused.push(EntitlementRefusal {
                name: name.to_string(),
                sku,
                reason: format!("{error:#}"),
            });
            return false;
        }
    }

    true
}

/// Extension facts type alias for `ExtraFacts`.
pub type ExtensionFacts = ExtraFacts;
