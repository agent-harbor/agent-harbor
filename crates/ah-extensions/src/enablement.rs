// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **EX12 — Enablement Resolution.** The single, shared resolver that turns the
//! merged `extensions` fragment (the general engine's output, with pins already
//! applied DURING the merge) plus the per-task/per-role `--with`/`--without`
//! overrides into the effective Extension set for a task — clamped by the paid-SKU
//! entitlement gate (EX9) and the admin disabled-state, and routed by the
//! manifest-derived `affects_sessions` classification (EX10).
//!
//! It lives in `ah_extensions` so the CLI, the launch path, and the REST server share
//! one definition. The pipeline is (matching `specs/Extensions.md`
//! §"Enablement Resolution"):
//!
//! 1. **Base set** = the merged `extensions.<name>.enabled = true` keys
//!    ([`fragment::enabled_flags`](crate::fragment::enabled_flags)). Because the
//!    per-extra keys are namespace-disjoint, this is the UNION of every scope's
//!    enabled Extensions **by construction** — there is no bespoke union-of-three
//!    pass. Pins on `extensions.<name>.enabled` are honored here because they were
//!    applied while the general engine merged the layers (EX11): a pinned `false`
//!    is not in the base, a pinned `true` cannot be removed.
//! 2. **Overrides.** `--with` / `--without` (and their REST/per-role
//!    equivalents) apply on top of the merged base for the *session-affecting*
//!    partition, `--without` beating a simultaneous `--with`, mirroring the
//!    `manager.auto-answer` post-merge order (this reuses
//!    [`floor::resolve_extras`](crate::floor::resolve_extras)). A
//!    `[[ui_plugins]]`-only Extension is workspace-scoped and always-on, so per-task
//!    overrides do not touch it.
//! 3. **Clamps.** The base-plus-overrides set is clamped by (a) the paid-SKU
//!    entitlement gate ([`enforce_entitlement`](crate::entitlement::enforce_entitlement))
//!    and (b) the disabled-state: an Extension whose merged `extensions.<name>.disabled`
//!    key is `true` is excluded and surfaced with its remediation
//!    (`extensions.<name>.remediation-file` markdown when set, else the inline
//!    `extensions.<name>.remediation` string). Grant enforcement is NOT a post-merge
//!    clamp — it is the pins applied during the merge in step 1.
//! 4. **Routing.** `affects_sessions = true` Extensions resolve **per-task and
//!    per-role** ([`ResolvedEnablement::session_extras`]); `[[ui_plugins]]`-only
//!    (`affects_sessions = false`) Extensions resolve **per-`(org, workspace)`** and
//!    are **always-on** for that workspace's surfaces
//!    ([`ResolvedEnablement::workspace_extras`]), never in a per-task set.
//!
//! There is no config-vs-database reconciliation here: a database repo `extras`
//! fragment sitting above the in-tree repo scope resolves by ordinary layer
//! precedence in the general merge, and the reform's db-repo-vs-in-tree
//! disagreement rides the standard [`config_core::ConflictRecord`] warning (CFG3).

use std::collections::BTreeMap;

use serde_json::Value as J;

use crate::entitlement::{EntitlementSource, enforce_entitlement};
use crate::floor::{ref_identity, resolve_extras};
use crate::fragment::{DisabledExtension, disabled_extensions, enabled_flags};
use crate::schema::{ExtensionManifest, load_extension};
use crate::store::ExtensionStore;

/// The manifest-derived facts the resolver needs about one Extension: where it is
/// selectable (`affects_sessions`, EX10) and whether it is a paid Extension whose
/// `paid_sku` must clear the entitlement gate (EX9). Both are read off the Extension
/// manifest, never from configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionFacts {
    /// Whether the Extension affects agent sessions (steers per-task/per-role vs
    /// per-`(org, workspace)` routing).
    pub affects_sessions: bool,
    /// The platform entitlement SKU when the Extension is paid, else `None`.
    pub paid_sku: Option<String>,
}

impl ExtensionFacts {
    /// Derive the resolver facts from a parsed Extension manifest: the EX10
    /// `affects_sessions` accessor and the EX9 `paid_sku`.
    pub fn from_manifest(manifest: &ExtensionManifest) -> Self {
        Self {
            affects_sessions: manifest.affects_sessions(),
            paid_sku: manifest.paid_sku().map(str::to_string),
        }
    }

    /// Classify the Extension `name` by loading its manifest from `store`: the
    /// `facts` callback the set resolvers ([`resolve_enablement`],
    /// [`resolve_role_extensions`](crate::role::resolve_role_extensions)) take.
    ///
    /// Returns `None` both when the store has no Extension by that name and when
    /// its manifest fails to load. The resolvers read `None` conservatively as a
    /// session-affecting Extension with no paid SKU, so an unresolvable name is
    /// never silently routed away from a session.
    pub fn from_store<S: ExtensionStore + ?Sized>(store: &S, name: &str) -> Option<Self> {
        let dir = store.extension_dir(name)?;
        let extra = load_extension(&dir).ok()?;
        Some(Self::from_manifest(&extra.manifest))
    }
}

/// An Extension excluded from the effective set because its merged
/// `extensions.<name>.disabled` key is `true` (the pinned admin fail-safe), carrying
/// the remediation to surface to the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisabledExclusion {
    /// The excluded Extension name.
    pub name: String,
    /// The remediation to surface: the `extensions.<name>.remediation-file` rendered
    /// markdown when a remediation file is set, else the inline
    /// `extensions.<name>.remediation` string.
    pub remediation: Option<String>,
    /// The full merged disabled/remediation state for the Extension.
    pub state: DisabledExtension,
}

/// An Extension refused by the paid-SKU entitlement gate (EX9): it declares a
/// `[pricing]` SKU the requesting org is not entitled to (or entitlement could
/// not be confirmed — fail-closed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntitlementRefusal {
    /// The refused Extension name.
    pub name: String,
    /// The SKU the Extension requires.
    pub sku: String,
    /// The fail-closed refusal reason (from [`enforce_entitlement`]).
    pub reason: String,
}

/// The resolved effective Extension set for a task, partitioned by classification and
/// carrying the clamp reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedEnablement {
    /// `affects_sessions = true` Extensions, resolved **per-task and per-role** (the
    /// merged base with the `--with`/`--without` overrides applied), in
    /// resolution order.
    pub session_extras: Vec<String>,
    /// `[[ui_plugins]]`-only (`affects_sessions = false`) Extensions, resolved
    /// **per-`(org, workspace)`** and always-on for the workspace's surfaces
    /// (per-task overrides do not apply), in name order.
    pub workspace_extras: Vec<String>,
    /// Extensions excluded by the disabled-state clamp, with remediation.
    pub disabled: Vec<DisabledExclusion>,
    /// Paid Extensions refused by the entitlement gate.
    pub entitlement_refused: Vec<EntitlementRefusal>,
}

/// The remediation to surface for a disabled Extension: the rendered
/// `remediation-file` markdown when a remediation file is set (falling back to
/// the inline string if the markdown is absent), else the inline
/// `extensions.<name>.remediation` string (Enablement Resolution step 3b).
fn resolve_remediation(state: &DisabledExtension) -> Option<String> {
    if state.remediation_file.is_some() {
        state.markdown.clone().or_else(|| state.remediation.clone())
    } else {
        state.remediation.clone()
    }
}

/// Resolve the effective Extension set for a task from the merged configuration and
/// the per-task/per-role overrides.
///
/// - `merged` is the merged configuration document from
///   [`config_core::load_all_with_injected`] (the `extensions` fragment across scopes
///   merged with the file layers, pins already applied).
/// - `with` / `without` are the per-task/per-role `--with` / `--without`
///   overrides. They apply to the **session-affecting** partition only;
///   `--without` beats a simultaneous `--with`.
/// - `facts` classifies an Extension *by name* into its [`ExtensionFacts`]
///   (`affects_sessions` + paid SKU). `None` means the manifest is unavailable;
///   such an Extension is routed conservatively as session-affecting with no SKU.
/// - `entitlement` + `org` back the EX9 paid-SKU clamp. A free Extension (no SKU)
///   never consults the source; a paid Extension is refused fail-closed unless the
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
    C: FnMut(&str) -> Option<ExtensionFacts>,
{
    // Step 1: base = the merged `extensions.<name>.enabled = true` keys (the UNION by
    // construction; pins were applied during the merge). `enabled_flags` yields a
    // deterministic (name-sorted) set — there is no cross-scope declared order for
    // namespace-disjoint per-extra keys.
    //
    // Partition the base by classification: session-affecting Extensions take the
    // per-task/per-role overrides; `[[ui_plugins]]`-only Extensions are workspace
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
    // A `--with` may name an Extension that is not in the base; it is classified below
    // and only kept if it is genuinely session-affecting (a per-task request can
    // never conjure a workspace-only surface).
    let session_candidates = resolve_extras(&session_base, with, without);

    let disabled_map = disabled_extensions(merged);
    let mut out = ResolvedEnablement::default();

    // Route + clamp the session partition.
    for reference in session_candidates {
        let name = ref_identity(&reference);
        let extra_facts = facts(&name);
        // A `--with`-introduced Extension that is actually `[[ui_plugins]]`-only is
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
    extra_facts: Option<ExtensionFacts>,
    disabled_map: &std::collections::BTreeMap<String, DisabledExtension>,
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

    // 3a: paid-SKU entitlement clamp (EX9). A free Extension (no SKU) is never
    // consulted; a paid Extension is refused fail-closed unless positively entitled.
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

// =============================================================================
// The final enablement-resolution step (Enabled-Practices EP1)
// =============================================================================
//
// `specs/Extensions.md` §"Slots": after the entitlement and disabled-state
// clamps, the effective set is checked as a whole — at most one effective
// provider of each exclusive slot, every provider declaring its slot's
// contract options, every `depends_on` Extension effective too and no
// `conflicts` Extension effective. Each failure is a configuration error
// reported before any session launches, explained with the origin of every
// enablement key involved.

/// One failure of the final enablement-resolution step. Each carries the
/// origin of every enablement key involved (rendered by the caller's origin
/// function, see [`describe_enablement_origin`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinalStepFailure {
    /// Two or more effective providers of an exclusive slot.
    ExclusiveSlot {
        /// The slot (`branching-model`).
        slot: String,
        /// Every effective provider with its enablement origin, by name.
        providers: Vec<(String, String)>,
    },
    /// A provider that does not declare one of its slot's contract options, or
    /// declares it with another type.
    ContractOption {
        /// The slot whose contract is not met.
        slot: String,
        /// The provider.
        provider: String,
        /// The contract option key.
        option: String,
        /// The type the contract requires.
        expected: crate::schema::OptionType,
        /// The type the provider declares, when it declares the key at all.
        found: Option<crate::schema::OptionType>,
        /// The provider's enablement origin.
        origin: String,
    },
    /// An effective Extension whose `depends_on` Extension is not effective.
    MissingDependency {
        /// The dependent Extension.
        extension: String,
        /// Its enablement origin.
        origin: String,
        /// The Extension it depends on.
        dependency: String,
        /// The dependency's enablement origin (typically "not set at any
        /// scope", an explicit `false`, or a disabled state).
        dependency_origin: String,
    },
    /// Two effective Extensions, one of which lists the other in `conflicts`.
    Conflict {
        /// The Extension declaring the conflict.
        extension: String,
        /// Its enablement origin.
        origin: String,
        /// The conflicting Extension.
        conflicting: String,
        /// The conflicting Extension's enablement origin.
        conflicting_origin: String,
    },
}

impl FinalStepFailure {
    /// What the failure is about, without any origin: two failures with the
    /// same subject are the same configuration problem, wherever its keys were
    /// set. Lets a writer tell a failure it would introduce from one that was
    /// already there.
    pub fn subject(&self) -> String {
        match self {
            FinalStepFailure::ExclusiveSlot { slot, providers } => format!(
                "exclusive:{slot}:{}",
                providers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(",")
            ),
            FinalStepFailure::ContractOption {
                slot,
                provider,
                option,
                ..
            } => format!("contract:{slot}:{provider}:{option}"),
            FinalStepFailure::MissingDependency {
                extension,
                dependency,
                ..
            } => format!("depends:{extension}:{dependency}"),
            FinalStepFailure::Conflict {
                extension,
                conflicting,
                ..
            } => format!("conflict:{extension}:{conflicting}"),
        }
    }
}

impl std::fmt::Display for FinalStepFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FinalStepFailure::ExclusiveSlot { slot, providers } => {
                let listed = providers
                    .iter()
                    .map(|(name, origin)| format!("'{name}' ({origin})"))
                    .collect::<Vec<_>>()
                    .join(" and ");
                write!(
                    f,
                    "exclusive slot '{slot}' has {} effective providers: {listed}; enable at \
                     most one in this scope (disable the other with `ah extensions disable`)",
                    providers.len()
                )
            }
            FinalStepFailure::ContractOption {
                slot,
                provider,
                option,
                expected,
                found,
                origin,
            } => match found {
                None => write!(
                    f,
                    "'{provider}' provides slot '{slot}' but does not declare its contract \
                     option '{option}' ({}) ({origin})",
                    expected.token()
                ),
                Some(found) => write!(
                    f,
                    "'{provider}' provides slot '{slot}' but declares its contract option \
                     '{option}' as {} instead of {} ({origin})",
                    found.token(),
                    expected.token()
                ),
            },
            FinalStepFailure::MissingDependency {
                extension,
                origin,
                dependency,
                dependency_origin,
            } => write!(
                f,
                "'{extension}' depends on '{dependency}', which is not effective here \
                 ('{extension}': {origin}; '{dependency}': {dependency_origin})"
            ),
            FinalStepFailure::Conflict {
                extension,
                origin,
                conflicting,
                conflicting_origin,
            } => write!(
                f,
                "'{extension}' conflicts with '{conflicting}', and both are effective \
                 ('{extension}': {origin}; '{conflicting}': {conflicting_origin})"
            ),
        }
    }
}

/// Every failure of one final-step check, in a stable order (slots in
/// registry order, then contracts, dependencies and conflicts by name).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalStepFailures(pub Vec<FinalStepFailure>);

impl FinalStepFailures {
    /// Whether the check passed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for FinalStepFailures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lines: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        f.write_str(&lines.join("; "))
    }
}

impl std::error::Error for FinalStepFailures {}

/// Run the final enablement-resolution step over `effective` — the names of
/// every Extension the earlier steps left effective (both the session and the
/// workspace partition, after the clamps).
///
/// - `manifest` returns an Extension's parsed manifest by name. An Extension
///   whose manifest is unavailable contributes no slot, dependency or conflict
///   (the launch paths already refuse a missing Extension, fail-closed).
/// - `origin` renders the origin of an Extension's enablement key by name,
///   for effective and non-effective names alike (see
///   [`describe_enablement_origin`]).
pub fn check_final_step<M, O>(
    effective: &[String],
    mut manifest: M,
    mut origin: O,
) -> Result<(), FinalStepFailures>
where
    M: FnMut(&str) -> Option<ExtensionManifest>,
    O: FnMut(&str) -> String,
{
    use std::collections::BTreeMap;

    // Name-sorted and de-duplicated, so the report does not depend on the
    // order the earlier steps produced.
    let names: std::collections::BTreeSet<String> =
        effective.iter().map(|reference| ref_identity(reference)).collect();
    let manifests: BTreeMap<String, ExtensionManifest> = names
        .iter()
        .filter_map(|name| manifest(name).map(|m| (name.clone(), m)))
        .collect();
    let mut failures = Vec::new();

    for slot in crate::slots::REGISTERED_SLOTS {
        let providers: Vec<&String> = manifests
            .iter()
            .filter(|(_, m)| m.provides.iter().any(|p| p == slot.name))
            .map(|(name, _)| name)
            .collect();
        if slot.cardinality == crate::slots::Cardinality::Exclusive && providers.len() > 1 {
            failures.push(FinalStepFailure::ExclusiveSlot {
                slot: slot.name.to_string(),
                providers: providers.iter().map(|name| ((*name).clone(), origin(name))).collect(),
            });
        }
        for provider in providers {
            let declared = &manifests[provider];
            for contract in slot.contract {
                let found = declared.option(contract.key).map(|o| o.option_type);
                if found != Some(contract.option_type) {
                    failures.push(FinalStepFailure::ContractOption {
                        slot: slot.name.to_string(),
                        provider: provider.clone(),
                        option: contract.key.to_string(),
                        expected: contract.option_type,
                        found,
                        origin: origin(provider),
                    });
                }
            }
        }
    }

    for (name, declared) in &manifests {
        for dependency in &declared.depends_on {
            if !names.contains(dependency) {
                failures.push(FinalStepFailure::MissingDependency {
                    extension: name.clone(),
                    origin: origin(name),
                    dependency: dependency.clone(),
                    dependency_origin: origin(dependency),
                });
            }
        }
    }

    // A conflict both sides declare is one conflict, reported once.
    let mut reported: std::collections::BTreeSet<(String, String)> = Default::default();
    for (name, declared) in &manifests {
        for conflicting in &declared.conflicts {
            if !names.contains(conflicting) {
                continue;
            }
            let pair = if name < conflicting {
                (name.clone(), conflicting.clone())
            } else {
                (conflicting.clone(), name.clone())
            };
            if reported.insert(pair) {
                failures.push(FinalStepFailure::Conflict {
                    extension: name.clone(),
                    origin: origin(name),
                    conflicting: conflicting.clone(),
                    conflicting_origin: origin(conflicting),
                });
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(FinalStepFailures(failures))
    }
}

/// Render where `name`'s enablement comes from in a resolution, for the final
/// step's diagnostics and `ah extensions enable|disable`:
///
/// - named by a per-task `--with` → `--with <name> (launch override)`;
/// - removed by `--without` → `--without <name> (launch override)`;
/// - otherwise the winning value of `extensions.<name>.enabled` and its scope
///   (`describe_scope` names the layer, typically with its file), plus the
///   pinning scope when the key is pinned;
/// - and, for a key no layer set, that it is not set at any scope.
pub fn describe_enablement_origin(
    name: &str,
    provenance: &config_core::provenance::Provenance,
    with: &[String],
    without: &[String],
    describe_scope: &dyn Fn(config_core::Scope) -> String,
) -> String {
    if without.iter().any(|reference| ref_identity(reference) == name) {
        return format!("--without {name} (launch override)");
    }
    if with.iter().any(|reference| ref_identity(reference) == name) {
        return format!("--with {name} (launch override)");
    }
    let key = crate::fragment::enabled_key(name);
    let Some(scope) = provenance.winner.get(&key).copied() else {
        return format!("{key} is not set at any scope");
    };
    let value = provenance
        .changes
        .get(&key)
        .and_then(|history| history.iter().rev().find(|(s, _)| *s == scope))
        .map(|(_, value)| value.to_string())
        .unwrap_or_else(|| "?".to_string());
    let mut out = if scope == config_core::Scope::BuiltIn {
        format!(
            "{key} = {value} as the built-in default of {}",
            crate::builtin::builtin_reference(name)
        )
    } else {
        format!("{key} = {value} at {}", describe_scope(scope))
    };
    if provenance.enforced.contains(&key) {
        if let Some(pin) = provenance.pinned_by.get(&key) {
            out.push_str(&format!(", pinned by {}", describe_scope(*pin)));
        }
    }
    let disabled = crate::fragment::disabled_key(name);
    if let Some(scope) = provenance.winner.get(&disabled) {
        out.push_str(&format!("; {disabled} set at {}", describe_scope(*scope)));
    }
    out
}

/// The active provider of a slot, and the values of its contract options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveProvider {
    /// The provider Extension's name.
    pub name: String,
    /// Each contract option's value in interpolation form: the stored
    /// `extensions.<name>.options.<key>` value, else the provider's declared
    /// default, else the contract's core default. A key with none of the
    /// three is absent.
    pub options: BTreeMap<String, String>,
}

/// "The active provider of slot `slot`" for core code
/// (`specs/Enabled-Practices.md` §"Slot-driven core behaviour"): the one
/// effective Extension whose manifest provides it, with its contract options
/// resolved from `merged` (the merged configuration document).
///
/// `Ok(None)` when no effective Extension provides the slot — a valid state
/// meaning "no practice of this kind". An unregistered slot, or more than one
/// provider of an exclusive slot (which the final step refuses before any
/// launch), is an error, so core code never silently picks one.
pub fn active_provider<M>(
    slot: &str,
    effective: &[String],
    merged: &J,
    mut manifest: M,
) -> Result<Option<ActiveProvider>, String>
where
    M: FnMut(&str) -> Option<ExtensionManifest>,
{
    let definition =
        crate::slots::slot(slot).ok_or_else(|| format!("'{slot}' is not a registered slot"))?;
    let mut providers: Vec<(String, ExtensionManifest)> = effective
        .iter()
        .map(|reference| ref_identity(reference))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|name| manifest(&name).map(|m| (name, m)))
        .filter(|(_, m)| m.provides.iter().any(|p| p == slot))
        .collect();
    if providers.len() > 1 && definition.cardinality == crate::slots::Cardinality::Exclusive {
        return Err(format!(
            "exclusive slot '{slot}' has {} effective providers ({}); the final enablement \
             step refuses this",
            providers.len(),
            providers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
        ));
    }
    let Some((name, declared)) = providers.pop() else {
        return Ok(None);
    };
    let mut options = BTreeMap::new();
    for contract in definition.contract {
        let stored =
            crate::fragment::option_value(merged, &name, contract.key).and_then(|v| match v {
                J::String(s) => Some(s.clone()),
                J::Bool(b) => Some(b.to_string()),
                J::Number(n) => Some(n.to_string()),
                _ => None,
            });
        let value = stored
            .or_else(|| {
                declared
                    .option(contract.key)
                    .and_then(|o| o.default.as_ref())
                    .map(|d| d.as_interpolation_string())
            })
            .or_else(|| contract.core_default.map(str::to_string));
        if let Some(value) = value {
            options.insert(contract.key.to_string(), value);
        }
    }
    Ok(Some(ActiveProvider { name, options }))
}
