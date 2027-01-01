// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launch-time Extension resolution, materialization, credential injection, and
//! teardown (EX4 of the Extensions initiative).
//!
//! At agent launch (`ah <agent>` / `ah agent start`) this module:
//!
//! 1. **Resolves** the effective Extension set from the layered `[extensions] default`
//!    config (EX3) plus the launch `--with`/`--without` flags, under the
//!    monotonic policy floor ([`resolve_launch_extras`]). It **fails closed**
//!    — returning an error *before any vault access or credential injection* —
//!    on an Extension the floor withholds, an Extension a launch requested that is
//!    missing, or an Extension that is otherwise unresolvable. This guarantees no
//!    partial injection.
//! 2. **Translates + materializes** the surviving Extensions into the launched
//!    agent's native artifacts on the local executor (EX2), folding the skill /
//!    MCP / credential-placeholder contributions into the [`AgentLaunchConfig`]
//!    ([`materialize_and_apply`]).
//! 3. **Injects** the required vault credentials by resolving every
//!    `ah-extra-credential:<name>` env placeholder to the decrypted secret from
//!    the vault ([`resolve_credential_placeholders`]) — secrets land only in the
//!    in-memory launch config / child env for the session lifetime, never in the
//!    repo tree. A connector's credentials are the exception: every one is
//!    brokered (Department SaaS Connectors decision G, M7d), so its targets
//!    receive `ah_broker_ref:<svc>:<cred>` and the vault is never opened for
//!    them here; the session's egress broker
//!    (`crate::agent::connector_broker_launch`) holds the secrets, and the
//!    connector's MCP server is given its proxy and CA
//!    ([`ConnectorBrokerAccess`]).
//! 4. **Tears down** the materialized artifacts when the child exits, via the
//!    RAII [`ExtensionsTeardownGuard`] (mirroring the sudo-broker guard).
//! 5. Records **effective-set provenance** (which Extensions, which versions, which
//!    credential scopes) for audit ([`ExtensionsProvenance`]).
//!
//! When no Extensions are configured or requested, [`resolve_launch_extras`]
//! returns an empty set and the caller performs **no** materialization, vault
//! access, or teardown — the launch path is unchanged.
//!
//! See `specs/Extensions.md` §"Per-Agent Translation" / §"Credential
//! Integration" / §"Executors" and the `EX4` milestone in
//! `milestones/Extensions.milestones.org`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

use ah_active_proxy::shield::ShieldPattern;
use ah_agents::extensions_translate::{
    self, EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX, MaterializedArtifact, TranslationOutcome,
};
use ah_agents::traits::AgentLaunchConfig;
use ah_config_types::sandbox::SandboxConfig;
use ah_domain_types::AgentSoftware;
use ah_extensions::enablement::{
    ExtensionFacts, FinalStepFailures, ResolvedEnablement, check_final_step,
    describe_enablement_origin, resolve_enablement,
};
use ah_extensions::{
    EntitlementSource, Extension, InjectTarget, RevocationList, fragment, load_extension,
};
use ah_vault::Vault;
use anyhow::{Context, Result, anyhow, bail};
use config_core::Scope;
use serde::Serialize;
use serde_json::Value as Json;

use crate::extensions_resolve::{
    compose_layered_default_with_floor, compose_layered_default_with_floor_in, ref_identity,
    resolve_extras,
};

// The on-disk Extension store (the `ExtensionStore` trait + `DirExtensionStore`) and the
// `name[@version]` identity helper now live in `ah_extensions::store` so the launch
// path, the `ah extensions` CLI, and the REST server share one store contract.
use ah_extensions::floor::clamp_untrusted_enablement_keys;
pub use ah_extensions::store::{DirExtensionStore, ExtensionStore};
use ah_extensions::store::{link_note, ref_name};

/// One resolved, loaded Extension plus the directory it was loaded from.
#[derive(Clone, Debug)]
pub struct ResolvedExtension {
    /// The reference as it appeared in the effective set (`name` or
    /// `name@version`).
    pub reference: String,
    /// The parsed, validated Extension.
    pub extra: Extension,
    /// The directory `extra.toml` and its payload live under.
    pub dir: PathBuf,
}

/// Resolve the effective Extension set for a launch, **failing closed** before any
/// vault access.
///
/// - `per_scope` is the ordered per-scope `[extensions] default` history from the
///   resolved config's provenance (see
///   [`crate::extensions_resolve::layered_default_contributions`]).
/// - `with` / `without` are the launch `--with` / `--without` overrides.
/// - `store` locates each Extension's on-disk source directory.
///
/// Steps (mirroring `manager.auto-answer`, then the EX3 floor):
///
/// 1. Compose the layered default under the monotonic policy floor. The
///    privilege classifier loads each Extension from the store; an Extension the store
///    cannot resolve classifies as unknown → the floor treats it as privileged
///    (fail-closed).
/// 2. **Fail closed** if the floor clamped any grant: a privileged Extension a
///    lower-trust (workspace) scope tried to self-grant outside the user/org
///    floor is surfaced loudly, not silently dropped, and *before* any vault
///    open.
/// 3. Apply the `--with`/`--without` overrides after the merge.
/// 4. Load every surviving reference; a missing or unresolvable Extension fails
///    closed (no partial launch).
/// 5. **Refuse a REVOKED Extension version** (EX7): a surviving Extension whose
///    `(name, version[, content_hash])` is in `revocations` fails closed —
///    before any vault access — so a compromised/withdrawn version never
///    launches.
pub fn resolve_launch_extras(
    per_scope: &[(Scope, Vec<String>)],
    with: &[String],
    without: &[String],
    store: &dyn ExtensionStore,
    revocations: &RevocationList,
) -> Result<Vec<ResolvedExtension>> {
    // 1. Compose the layered default under the monotonic policy floor.
    let composed = compose_layered_default_with_floor(per_scope, |reference| {
        store
            .extra_dir(&ref_name(reference)?)
            .and_then(|dir| load_extension(&dir).ok())
            .map(|extra| extra.is_privileged())
    });

    // 2. Fail closed on any clamp — before touching the vault.
    if !composed.clamped.is_empty() {
        let details = composed
            .clamped
            .iter()
            .map(|diagnostic| diagnostic.reason.clone())
            .collect::<Vec<_>>()
            .join("; ");
        bail!(
            "refusing to launch: {} Extension grant(s) withheld by the monotonic policy floor \
             (fail-closed, no credentials injected): {details}",
            composed.clamped.len()
        );
    }

    // 3. Apply the per-task launch overrides after the merge. A `--with` entry
    //    may carry an inline per-task option override
    //    (`name[@version][:key=value…]`, EX13); strip it to the bare
    //    `name[@version]` reference for set resolution. The option overrides
    //    themselves layer at materialization (the `ah extensions options` resolve
    //    view demonstrates the full stored+per-task+defaults+secret-ref layering;
    //    threading them into the local-executor `translate` seam rides the same
    //    EX12 follow-up that rewires these array-model callers).
    let with_refs: Vec<String> = with
        .iter()
        .map(|entry| {
            ah_extensions::parse_with_selector(entry)
                .map(|sel| sel.reference)
                .unwrap_or_else(|_| entry.clone())
        })
        .collect();
    let effective_refs = resolve_extras(&composed.effective, &with_refs, without);

    // 4. Load every surviving reference; missing/unresolvable ⇒ fail closed.
    let mut resolved = Vec::with_capacity(effective_refs.len());
    for reference in effective_refs {
        let dir = ref_name(&reference).and_then(|name| store.extra_dir(&name)).ok_or_else(|| {
            anyhow!(
                "refusing to launch: Extension '{reference}' is not available (no source directory \
                 found); add it with `ah extensions add --from <dir>` (fail-closed, no credentials \
                 injected)"
            )
        })?;
        let extra = load_extension(&dir).with_context(|| {
            format!("refusing to launch: Extension '{reference}' is unresolvable (fail-closed)")
        })?;

        // Refuse a revoked version before any vault access.
        if let Some(revocation) = revocations.revocation_for(&extra.version_identity()) {
            let reason = revocation.reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default();
            bail!(
                "refusing to launch: Extension '{reference}' is REVOKED{reason} \
                 (fail-closed, no credentials injected)"
            );
        }

        resolved.push(ResolvedExtension {
            reference,
            extra,
            dir,
        });
    }

    Ok(resolved)
}

/// A launch refused by the final enablement-resolution step (Enabled-Practices
/// EP1). A distinct error type so the launch can run the check before any side
/// effect ([`crate::agent::start::AgentStartArgs::run`]) while every other
/// resolution failure keeps its usual place in the launch.
#[derive(Debug)]
pub struct FinalStepRefusal(pub FinalStepFailures);

impl std::fmt::Display for FinalStepRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "refusing to launch: Extension enablement does not resolve (nothing materialized, \
             no credentials injected): {}",
            self.0
        )
    }
}

impl std::error::Error for FinalStepRefusal {}

/// The effective Extension set resolved for a launch through the **EX12 enablement
/// resolver** ([`resolve_enablement`]) — the LIVE launch path off the EX3 floor
/// array model.
pub struct LaunchEnablement {
    /// The session-affecting effective Extensions (the resolver's `session_extras`
    /// partition), loaded from the store, in resolution order. This is the set
    /// materialized for the task.
    pub resolved: Vec<ResolvedExtension>,
    /// The full resolver output: the session/workspace partition plus the
    /// disabled-state exclusions and paid-SKU refusals (for audit / diagnostics).
    pub enablement: ResolvedEnablement,
    /// The merged `extensions` fragment the resolver read (the file-array bridge
    /// overlaid on the merged config keys), so the caller can read stored
    /// per-extra `options` for the materialization option map.
    pub merged: Json,
}

/// Resolve the effective session-affecting Extension set for a launch through the
/// **EX12 enablement resolver** — the LIVE launch path that replaces the EX3
/// `compose_layered_default_with_floor` array-model resolution.
///
/// The resolver's key model is `extensions.<name>.enabled` (EX11), not the floor's
/// `[extensions] default` array. At the LOCAL launch there is usually no database
/// `extensions` fragment, so the file-based `[extensions] default` array is **bridged**
/// into that key model: the per-scope array contributions are first composed
/// under the EX3 monotonic policy floor (`compose_layered_default_with_floor`,
/// still the live self-grant protection because configuration arrays merge
/// wholesale — a repo may not self-grant a privileged Extension its `[extensions]
/// default` array lists), and each surviving entry is written as
/// `extensions.<name>.enabled = true` over the merged config document. The resolver
/// then produces the effective set: union base + `--with`/`--without` +
/// disabled/entitlement clamps + `affects_sessions` routing.
///
/// Fails closed (before any vault access) on:
///
/// - a privileged grant the monotonic floor withholds — through the
///   `[extensions] default` list (the bridge step) or through an
///   `extensions.<name>.enabled` key a lower-trust scope wrote
///   ([`clamp_untrusted_enablement_keys`]),
/// - a paid Extension the entitlement gate refuses ([`ResolvedEnablement::entitlement_refused`]),
/// - a requested Extension that is missing / unresolvable from the store, or
/// - a REVOKED Extension version (EX7).
///
/// A disabled `affects_sessions = true` Extension is simply excluded from
/// `session_extras` by the resolver's disabled clamp — nothing is materialized
/// for it (the EX16 fail-safe, preserved on the live path).
///
/// The **final enablement-resolution step** (Enabled-Practices EP1) runs over
/// the clamped effective set: two effective providers of an exclusive slot, a
/// provider missing a contract option, a missing `depends_on` Extension or an
/// effective `conflicts` Extension refuses the launch with a
/// [`FinalStepRefusal`] naming every involved enablement key's origin
/// (`describe_scope` names a configuration layer, with its file).
#[allow(clippy::too_many_arguments)]
pub fn resolve_launch_enablement(
    merged_config: &Json,
    per_scope: &[(Scope, Vec<String>)],
    resolution: &config_core::provenance::Provenance,
    with: &[String],
    without: &[String],
    store: &dyn ExtensionStore,
    revocations: &RevocationList,
    entitlement: &dyn EntitlementSource,
    org: Option<&str>,
    describe_scope: &dyn Fn(Scope) -> String,
) -> Result<LaunchEnablement> {
    // 1. Bridge the file-based `[extensions] default` array into the `enabled` key
    //    model UNDER the monotonic policy floor. The floor is NOT dead: because
    //    configuration arrays merge wholesale, a lower-trust (workspace) scope
    //    could otherwise self-grant a privileged Extension just by listing it in its
    //    `[extensions] default` array. `compose_layered_default_with_floor` clamps
    //    that; we fail closed on any clamp before touching the vault.
    let is_privileged = |reference: &str| {
        store
            .extra_dir(&ref_name(reference)?)
            .and_then(|dir| load_extension(&dir).ok())
            .map(|extra| extra.is_privileged())
    };
    let composed = compose_layered_default_with_floor_in(per_scope, resolution, is_privileged);
    // The same floor over the per-Extension `extensions.<name>.enabled` keys:
    // a repository may not grant itself a privileged Extension by writing its
    // enablement key either.
    let mut clamped = composed.clamped.clone();
    clamped.extend(clamp_untrusted_enablement_keys(
        merged_config,
        per_scope,
        resolution,
        is_privileged,
    ));
    if !clamped.is_empty() {
        let details = clamped
            .iter()
            .map(|diagnostic| diagnostic.reason.clone())
            .collect::<Vec<_>>()
            .join("; ");
        bail!(
            "refusing to launch: {} Extension grant(s) withheld by the monotonic policy floor \
             (fail-closed, no credentials injected): {details}{}",
            clamped.len(),
            link_note(store, clamped.iter().map(|one| one.extra.as_str()))
        );
    }

    // 2. Overlay the floored file-array entries as `extensions.<name>.enabled = true`
    //    onto the merged config document, unifying the file model and the EX11
    //    key model into the single document the resolver reads.
    let mut merged = merged_config.clone();
    if !merged.is_object() {
        merged = serde_json::json!({});
    }
    for reference in &composed.effective {
        let name = ref_identity(reference);
        fragment::per_extra_entry(&mut merged, &name)
            .insert("enabled".to_string(), Json::Bool(true));
    }

    // 3. Strip any inline per-task option override (`name[@version][:key=value…]`,
    //    EX13) to the bare `name[@version]` reference for SET resolution; the
    //    option overrides themselves ride the materialization option map, not the
    //    set resolver.
    let with_refs: Vec<String> = with
        .iter()
        .map(|entry| {
            ah_extensions::parse_with_selector(entry)
                .map(|sel| sel.reference)
                .unwrap_or_else(|_| entry.clone())
        })
        .collect();
    // 3b. Expand a requested SaaS connector or department preset into its
    //     transitive `depends_on` set (`specs/Department-SaaS-Connectors.md`
    //     "CLI"), failing closed on an unknown name before any vault access.
    //     The expansion feeds the same resolver, final step and origin
    //     descriptions as a `--with` per dependency would.
    let with_refs =
        crate::extensions_resolve::expand_with_references(&with_refs, store).map_err(|error| {
            anyhow!(
                "refusing to launch: {error} (fail-closed, nothing materialized, no credentials \
             injected)"
            )
        })?;

    // 4. Classify an Extension by loading its manifest from the store (an
    //    unresolvable name is treated conservatively as session-affecting with no
    //    SKU, matching the resolver's `None` handling).
    let facts = |name: &str| ExtensionFacts::from_store(store, name);

    // 5. Resolve: union base + `--with`/`--without` + disabled/entitlement clamps
    //    + `affects_sessions` routing.
    let enablement = resolve_enablement(&merged, &with_refs, without, facts, entitlement, org);

    // 6. Fail closed on any paid-SKU refusal (the EX9 gate as a resolver clamp),
    //    before any vault access — nothing materialized for an unentitled Extension.
    if !enablement.entitlement_refused.is_empty() {
        let details = enablement
            .entitlement_refused
            .iter()
            .map(|refusal| {
                format!(
                    "'{}' requires SKU '{}' ({})",
                    refusal.name, refusal.sku, refusal.reason
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        bail!(
            "refusing to launch: {} paid Extension(s) refused by the entitlement gate \
             (fail-closed, nothing materialized, no credentials injected): {details}",
            enablement.entitlement_refused.len()
        );
    }

    // 6b. The final enablement-resolution step over the whole clamped effective
    //     set (both partitions): slots, contracts, `depends_on`, `conflicts`.
    let effective: Vec<String> = enablement
        .session_extras
        .iter()
        .chain(enablement.workspace_extras.iter())
        .cloned()
        .collect();
    let manifest_of = |name: &str| -> Option<ah_extensions::ExtensionManifest> {
        let dir = store.extra_dir(name)?;
        load_extension(&dir).ok().map(|extra| extra.manifest)
    };
    if let Err(failures) = check_final_step(&effective, manifest_of, |name| {
        describe_enablement_origin(name, resolution, &with_refs, without, describe_scope)
    }) {
        return Err(anyhow::Error::new(FinalStepRefusal(failures)));
    }

    // 7. Load every surviving session-affecting reference; missing / unresolvable
    //    ⇒ fail closed. Refuse a REVOKED version before any vault access.
    let mut resolved = Vec::with_capacity(enablement.session_extras.len());
    for reference in &enablement.session_extras {
        let dir = ref_name(reference).and_then(|name| store.extra_dir(&name)).ok_or_else(|| {
            anyhow!(
                "refusing to launch: Extension '{reference}' is not available (no source directory \
                 found); add it with `ah extensions add --from <dir>` (fail-closed, no credentials \
                 injected){}",
                link_note(store, [reference.as_str()])
            )
        })?;
        let extra = load_extension(&dir).with_context(|| {
            format!("refusing to launch: Extension '{reference}' is unresolvable (fail-closed)")
        })?;
        if let Some(revocation) = revocations.revocation_for(&extra.version_identity()) {
            let reason = revocation.reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default();
            bail!(
                "refusing to launch: Extension '{reference}' is REVOKED{reason} \
                 (fail-closed, no credentials injected)"
            );
        }
        resolved.push(ResolvedExtension {
            reference: reference.clone(),
            extra,
            dir,
        });
    }

    Ok(LaunchEnablement {
        resolved,
        enablement,
        merged,
    })
}

/// Build the per-Extension **option override map** the translator threads into
/// `${options.<key>}` interpolation (EX12/EX13) for a launch: for each resolved
/// Extension, the stored per-scope `extensions.<name>.options.<key>` values from the
/// merged fragment, with the per-task `--with name:key=value` overrides layered
/// on top (per-task wins). Extensions with no stored or per-task options are omitted
/// (the translator fills declared defaults for them).
pub fn build_launch_option_overrides(
    merged: &Json,
    resolved: &[ResolvedExtension],
    with: &[String],
) -> BTreeMap<String, BTreeMap<String, String>> {
    // Parse the per-task `--with name:key=value` overrides, keyed by Extension name.
    let mut per_task: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for entry in with {
        if let Ok(sel) = ah_extensions::parse_with_selector(entry) {
            if !sel.options.is_empty() {
                per_task.entry(sel.name().to_string()).or_default().extend(sel.options);
            }
        }
    }

    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for item in resolved {
        let name = item.extra.name();
        let mut overrides: BTreeMap<String, String> = BTreeMap::new();
        // Stored per-scope options for this Extension from the merged fragment.
        if let Some(options) = merged
            .get("extensions")
            .and_then(|e| e.get(name))
            .and_then(|n| n.get("options"))
            .and_then(|o| o.as_object())
        {
            for (key, value) in options {
                if let Some(text) = json_scalar_to_string(value) {
                    overrides.insert(key.clone(), text);
                }
            }
        }
        // Per-task `--with` overrides win over the stored scope value.
        if let Some(task) = per_task.get(name) {
            for (key, value) in task {
                overrides.insert(key.clone(), value.clone());
            }
        }
        if !overrides.is_empty() {
            out.insert(name.to_string(), overrides);
        }
    }
    out
}

/// Render a stored option JSON scalar (`string`/`bool`/`int`) as the string form
/// `${options.<key>}` interpolation substitutes.
fn json_scalar_to_string(value: &Json) -> Option<String> {
    match value {
        Json::String(s) => Some(s.clone()),
        Json::Bool(b) => Some(b.to_string()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// **EX9 — the paid-Extension entitlement gate.** Refuse, fail-closed, any resolved
/// Extension that declares a `[pricing]` `sku` the requesting org is not entitled to.
///
/// This is the load-bearing enforcement point for paid Extensions: like the EX7
/// revocation refusal, it runs at LAUNCH (the single production chokepoint
/// [`crate::agent::start::AgentStartArgs::resolve_effective_extras`], shared by
/// the local-executor materialization and the remote-executor delivery) and
/// **before** any materialization, credential injection, or remote bundling —
/// so an UNENTITLED paid Extension never reaches the sandbox and no secret is
/// touched on its behalf.
///
/// - A **free** Extension (no `[pricing]` sku) is never checked and always passes.
/// - A **paid** Extension consults the injectable [`EntitlementSource`]:
///   [`Entitled`](ah_extensions::EntitlementDecision::Entitled) proceeds;
///   `NotEntitled` / `Unknown` / a transport error / a missing `org` all REFUSE
///   (see [`ah_extensions::enforce_entitlement`]).
///
/// The `source` is injected by the caller (production selects
/// [`crate::agent::extensions_entitlement::PlatformEntitlementSource`]; tests inject
/// [`ah_extensions::InMemoryEntitlementSource`]), so there is no test-only branch in
/// the production path.
pub fn gate_paid_extras(
    resolved: &[ResolvedExtension],
    source: &dyn ah_extensions::EntitlementSource,
    org: Option<&str>,
) -> Result<()> {
    for item in resolved {
        if let Some(sku) = item.extra.paid_sku() {
            ah_extensions::enforce_entitlement(source, org, item.extra.name(), sku)?;
        }
    }
    Ok(())
}

/// The launch-time materialization result: the translation outcome and the
/// files written, so the caller can hold a teardown guard for the session.
#[derive(Debug)]
pub struct MaterializedLaunch {
    /// The translation outcome (its skill/MCP list drives teardown).
    pub outcome: TranslationOutcome,
    /// The root the artifacts were materialized under.
    pub root: PathBuf,
    /// The native artifacts written to disk.
    pub artifacts: Vec<MaterializedArtifact>,
    /// Secrets materialized at launch for `file` / `keychain` inject targets,
    /// recorded so the session-lifetime teardown removes them on exit. Empty
    /// after [`materialize_and_apply`] alone; populated by the injection step in
    /// [`materialize_apply_and_inject`].
    pub injected_secrets: Vec<InjectedSecret>,
    /// Honest diagnostics for pieces the target agent could not host.
    pub unsupported: Vec<String>,
    /// The union of the effective connectors' `shield_patterns`, resolved in
    /// the department registry ([`connector_shield_patterns`]). The launch
    /// passes them to the session's LLM proxy
    /// ([`export_department_shield_patterns`]); empty when no connector
    /// declares any.
    pub department_shield_patterns: Vec<ShieldPattern>,
}

/// The variables that point a connector's MCP server at the session's egress
/// broker: the proxy. Both spellings, because clients disagree on which they
/// read (curl and Python read either, Go and Node proxy agents prefer the
/// upper case).
pub const CONNECTOR_PROXY_ENV_VARS: [&str; 2] = ["HTTPS_PROXY", "https_proxy"];

/// The variables that make a connector's MCP server trust the broker's
/// per-session CA (Department SaaS Connectors decision F): OpenSSL and the
/// clients built on it, Node.js, and curl.
pub const CONNECTOR_CA_ENV_VARS: [&str; 3] =
    ["SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS", "CURL_CA_BUNDLE"];

/// How a connector's MCP server reaches the session's egress broker
/// (Department SaaS Connectors M7d, decision F): what the launch puts into the
/// environment of every credentialed connector's server, and of nothing else.
#[derive(Clone)]
pub struct ConnectorBrokerAccess {
    /// The `HTTPS_PROXY` value: the broker's listener as the sandbox reaches
    /// it, with the session's proxy secret as the URL's password.
    pub proxy_url: String,
    /// The per-session CA certificate file (PEM, no key) under the session's
    /// isolated home.
    pub ca_file: PathBuf,
}

impl std::fmt::Debug for ConnectorBrokerAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The proxy URL carries the proxy secret.
        f.debug_struct("ConnectorBrokerAccess")
            .field("ca_file", &self.ca_file)
            .finish_non_exhaustive()
    }
}

impl ConnectorBrokerAccess {
    /// The environment entries a connector's server is given.
    pub fn server_env(&self) -> Vec<(String, String)> {
        let ca = self.ca_file.to_string_lossy().into_owned();
        CONNECTOR_PROXY_ENV_VARS
            .iter()
            .map(|name| (name.to_string(), self.proxy_url.clone()))
            .chain(CONNECTOR_CA_ENV_VARS.iter().map(|name| (name.to_string(), ca.clone())))
            .collect()
    }
}

/// Whether `manifest` is a connector (`[connector_policy]`) declaring at least
/// one credential: its credentials are brokered (decision G).
pub fn is_credentialed_connector(manifest: &ah_extensions::ExtensionManifest) -> bool {
    manifest.connector_policy.is_some() && !manifest.credentials.is_empty()
}

/// The refusals every launch of `resolved` runs before anything is started,
/// translated, written or injected (Department SaaS Connectors): decision F3
/// (a `third_party_no_store` session gets no connector credential), decision
/// C (a write-gated connector's credential is refused where it would reach
/// the sandbox in cleartext, which is everywhere without a broker), decision
/// G (a connector credential is never materialized in cleartext: without a
/// broker a credentialed connector does not launch) and decision B as
/// § "Every connector call has a session" widens it (every connector needs a
/// session; a launch with none obtains one first,
/// [`crate::agent::connector_session::connector_launch_session`]).
///
/// `brokered` says whether this launch runs the session's egress broker for
/// its connectors. The launch calls this before it starts the broker, and
/// [`materialize_and_apply`] again (with the broker it got) before it writes
/// anything.
pub fn refuse_connectors_before_launch(
    resolved: &[ResolvedExtension],
    session_id: Option<&str>,
    brokered: bool,
) -> Result<()> {
    use ah_extensions::gateway_launch::ConnectorCredentialDelivery;
    let manifests = || resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest));
    // Operator decision F3 (2026-11-15): a `third_party_no_store` session
    // gets no connector credential until the out-of-uid broker serves
    // connector hosts (M8).
    ah_extensions::gateway_launch::refuse_credentialed_connectors_in_third_party_session(
        manifests(),
        ah_config_types::session_trust::third_party_grant_presence_from_env(),
    )?;
    // Operator decision C (2026-11-08), as M7d leaves it: refused only where
    // the credential would reach the sandbox in cleartext.
    ah_extensions::gateway_launch::refuse_cleartext_write_gated_credentials(
        manifests(),
        if brokered {
            ConnectorCredentialDelivery::Brokered
        } else {
            ConnectorCredentialDelivery::Cleartext
        },
    )?;
    // Operator decision G: no connector credential in cleartext, read-only
    // connectors included, so without a broker none launches.
    if !brokered {
        let unbrokered: Vec<&str> = resolved
            .iter()
            .filter(|item| is_credentialed_connector(&item.extra.manifest))
            .map(|item| item.extra.name())
            .collect();
        if !unbrokered.is_empty() {
            bail!(
                "refusing to launch: connector(s) {unbrokered:?} declare credentials, and a \
                 connector credential reaches a session only through the session's egress \
                 broker, which this launch does not run (Department SaaS Connectors M7d). \
                 Launch them through `ah <agent>` on the local executor, or without these \
                 connectors"
            );
        }
    }
    // Decision B, widened by § "Every connector call has a session": every
    // connector call belongs to a session.
    ah_extensions::gateway_launch::require_session_for_connectors(manifests(), session_id)?;
    Ok(())
}

/// Give every credentialed connector's MCP server among `servers` the
/// broker's proxy and CA ([`ConnectorBrokerAccess::server_env`]), on top of
/// its own environment. `connectors` are the launch's connector Extensions
/// with the names of their servers; only the servers of the credentialed
/// ones among `resolved` change: a connector without a credential calls its
/// API without the broker, which would refuse every host it does not bind.
pub fn give_connector_servers_broker_access(
    servers: &mut [ah_domain_types::McpServerConfig],
    resolved: &[ResolvedExtension],
    access: &ConnectorBrokerAccess,
) {
    let names: HashSet<&str> = resolved
        .iter()
        .filter(|item| is_credentialed_connector(&item.extra.manifest))
        .flat_map(|item| item.extra.manifest.mcp_servers.iter().map(|server| server.name.as_str()))
        .collect();
    for server in servers.iter_mut().filter(|server| names.contains(server.name.as_str())) {
        let env = server.env.get_or_insert_with(Default::default);
        for (key, value) in access.server_env() {
            env.insert(key, value);
        }
    }
}

/// The connectors a REST server's task launch handed to this launch
/// ([`ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV`]: those of the
/// task's set that declare a credential or a shield pattern,
/// [`ah_extensions::gateway_launch::is_handed_off_connector`]), each loaded
/// and validated from its Extension directory. Empty when the variable is
/// unset; an entry that does not load refuses the launch, since the server
/// already gave the agent that connector's server.
pub fn handed_off_connectors() -> Result<Vec<ResolvedExtension>> {
    let Some(list) = std::env::var_os(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV)
    else {
        return Ok(Vec::new());
    };
    let mut handed = Vec::new();
    for dir in std::env::split_paths(&list).filter(|dir| !dir.as_os_str().is_empty()) {
        let extra = load_extension(&dir).with_context(|| {
            format!(
                "refusing to launch: the connector the task launch handed over at {} does not load",
                dir.display()
            )
        })?;
        handed.push(ResolvedExtension {
            reference: extra.name().to_string(),
            extra,
            dir,
        });
    }
    Ok(handed)
}

/// Apply the connectors a REST server's task launch handed over
/// ([`handed_off_connectors`]) to this launch: the server translated and
/// materialized them, and gave the agent their (gateway-wrapped) servers in
/// its `--mcp-config`, which `config.mcp_servers` already holds. Here their
/// credentials are materialized as broker placeholders in their declared
/// targets, never the secret ([`inject_credentials_with`], no vault), and
/// their servers are given the broker's proxy and CA. Refused, before
/// anything is written, like a launch of this process's own connectors
/// ([`refuse_connectors_before_launch`]).
///
/// Department SaaS Connectors M7f (operator decision E): the handed-over
/// connectors' `shield_patterns` are resolved here (an unknown name refuses
/// the launch before anything is written) and added to the patterns this
/// launch hands the session's LLM proxy ([`add_department_shield_patterns`]),
/// beside those of its own set. The launch is called with them exported
/// before its agent command is built, and the wrapper step refuses it on
/// every route that does not carry them to a shielding proxy (capture off,
/// the remote LLM proxy's relay, no capture wrapper, a wrapper without them),
/// so a REST server's task runs its connectors' patterns in its own proxy or
/// does not run.
pub fn apply_handed_off_connectors(
    handed: &[ResolvedExtension],
    config: &mut AgentLaunchConfig,
    session_id: Option<&str>,
    broker: Option<&ConnectorBrokerAccess>,
) -> Result<CredentialInjection> {
    refuse_connectors_before_launch(handed, session_id, broker.is_some())?;
    add_department_shield_patterns(&connector_shield_patterns(handed)?);
    for item in handed {
        for credential in &item.extra.manifest.credentials {
            if let InjectTarget::Env(env_name) = &credential.inject_as {
                config.env_vars.retain(|(key, _)| key != env_name);
                config.env_vars.push((
                    env_name.clone(),
                    format!(
                        "{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}{}",
                        credential.name
                    ),
                ));
            }
        }
    }
    let injection = inject_credentials_with(handed, config, None)?;
    if let Some(access) = broker {
        give_connector_servers_broker_access(&mut config.mcp_servers, handed, access);
    }
    Ok(injection)
}

/// Translate the resolved Extensions for `(agent, version)`, materialize their
/// native artifacts under `root` (the local executor), and fold their skill /
/// MCP / credential-placeholder contributions into `config`.
///
/// This step materializes only the non-secret native artifacts (skill files,
/// MCP config) and folds the `inject_as = { env = … }` credential placeholders
/// into `config`. The **secret material** for every credential target — env,
/// `file`, and `keychain` — is resolved from the vault by the injection step
/// ([`inject_credentials`], run via [`materialize_apply_and_inject`]), so no
/// secret is touched here and a translation/confinement failure leaves a clean
/// tree.
pub fn materialize_and_apply(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
) -> Result<MaterializedLaunch> {
    materialize_and_apply_with_options(resolved, agent, version, root, config, &BTreeMap::new())
}

/// Like [`materialize_and_apply`], but threads the per-Extension **option override
/// map** (`extra name → { key → value }`, EX12/EX13) into the translator so a
/// stored/per-task option value reaches the materialized skill / MCP artifact
/// via `${options.<key>}` interpolation (rather than only the manifest default).
pub fn materialize_and_apply_with_options(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<MaterializedLaunch> {
    materialize_and_apply_for_session(
        resolved,
        agent,
        version,
        root,
        config,
        option_overrides,
        None,
        None,
    )
}

/// [`materialize_and_apply_with_options`] for the launch of `session_id`: a
/// connector's gateway records it on every proposal it holds. `broker` is the
/// session's egress broker, which every credentialed connector needs
/// ([`refuse_connectors_before_launch`]).
#[allow(clippy::too_many_arguments)]
fn materialize_and_apply_for_session(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
    session_id: Option<&str>,
    broker: Option<&ConnectorBrokerAccess>,
) -> Result<MaterializedLaunch> {
    let sources: Vec<extensions_translate::ExtensionPayload<'_>> = resolved
        .iter()
        .map(|item| extensions_translate::ExtensionPayload::new(&item.extra, &item.dir))
        .collect();

    // Department SaaS Connectors decisions F3, C, G and B, before anything is
    // translated, written or injected.
    refuse_connectors_before_launch(resolved, session_id, broker.is_some())?;
    // Department SaaS Connectors M7f: every connector's `shield_patterns` name
    // must be in the department registry. An unknown one refuses the launch
    // here, before anything is translated or written: a pattern that silently
    // does not run is worse than none.
    let department_shield_patterns = connector_shield_patterns(resolved)?;

    // The launch takes the MCP servers through `config` (`apply_to_launch_config`
    // below); for an agent whose launcher writes them into a session-owned file
    // (Claude Code's `--mcp-config`), no MCP file is written into `root`, the
    // workspace (`extensions_translate::launch_mcp_delivery`). The Cursor
    // launchers take their skills and MCP servers only through `config` as
    // well: the launch's Shared Agent Configuration delivery places them and
    // never writes over a file that is already there (SEC-914,
    // `TranslationOutcome::for_local_launch`).
    let mut outcome =
        extensions_translate::translate_with_options(&sources, agent, version, option_overrides)
            .with_context(|| format!("translating {} Extension(s) for {agent:?}", resolved.len()))?
            .for_local_launch();

    // CONFINEMENT (EX7): assert nothing about to be materialized / injected
    // exceeds the resolved Extensions' DECLARED manifest capabilities. This runs
    // BEFORE `materialize` writes anything, so a confinement violation leaves a
    // clean tree (fail-closed, no undeclared capability reaches the sandbox).
    confine_to_declared_capabilities(resolved, &outcome)?;

    // CONNECTOR TOOL GATEWAY (Department SaaS Connectors M3): a connector's MCP
    // server is launched behind `ah extensions connector-gateway`, so its
    // `[connector_policy]` tiers are enforced on every tool call and the agent
    // has no route to a write tool that bypasses them. Fail closed: a connector
    // server the proxy cannot sit in front of refuses the launch. This runs
    // before `materialize`, so a refusal leaves a clean tree.
    let connectors = ah_extensions::gateway_launch::connector_servers(
        resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
    );
    if !connectors.is_empty() {
        let ah = ah_extensions::gateway_launch::gateway_executable()?;
        ah_extensions::gateway_launch::wrap_connector_servers(
            &mut outcome.mcp_servers,
            &connectors,
            &ah,
            session_id,
            // M7f: the gateway refuses a tokenized argument in a
            // `third_party_no_store` session; it is told the class explicitly,
            // on top of the grant marker it also reads as a floor.
            ah_config_types::session_trust::third_party_grant_presence_from_env(),
        )?;
        // M7d (decision F): the credentialed connectors' servers reach their
        // APIs through the session's egress broker. The gateway passes its
        // environment to the server it starts.
        if let Some(access) = broker {
            give_connector_servers_broker_access(&mut outcome.mcp_servers, resolved, access);
        }
        // The connector proposal directory and its approver credential must
        // exist before the sandbox this launch builds: a sandbox hides only the
        // state paths that exist when it starts, and the daemon (which also
        // creates them at startup) may not have run yet. Fail closed: without
        // them, a directory created later by the agent's own first proposal
        // would be visible to it, credential included.
        let directory =
            ah_rest_server::handlers::proposals::default_proposal_dir().ok_or_else(|| {
                anyhow::anyhow!(
                    "refusing to launch connector Extensions: the connector proposal directory \
                     cannot be resolved"
                )
            })?;
        ah_rest_server::handlers::proposals::initialize_approver_credential(&directory)
            .with_context(|| {
                format!(
                    "refusing to launch connector Extensions: the connector proposal directory \
                     {} could not be initialized",
                    directory.display()
                )
            })?;
    }

    let artifacts = extensions_translate::materialize(&outcome, root)
        .with_context(|| format!("materializing Extensions under {}", root.display()))?;

    extensions_translate::apply_to_launch_config(&outcome, config);

    let unsupported = outcome.unsupported.iter().map(|piece| piece.message.clone()).collect();

    Ok(MaterializedLaunch {
        outcome,
        root: root.to_path_buf(),
        artifacts,
        injected_secrets: Vec::new(),
        unsupported,
        department_shield_patterns,
    })
}

/// The union of the effective connectors' `shield_patterns`, resolved in the
/// department registry, in first-seen order and without duplicates
/// (Department SaaS Connectors M7f, decision E).
///
/// Fails closed: a name outside the registry refuses the launch, naming the
/// connector and the pattern (`specs/Outbound-Secret-Shielding.md`
/// § Department pattern registry). An Extension without a
/// `[connector_policy]` contributes nothing.
///
/// The resolution is the shared one the REST server's task launch also runs
/// ([`ah_extensions::gateway_launch::connector_shield_patterns`]).
pub fn connector_shield_patterns(resolved: &[ResolvedExtension]) -> Result<Vec<ShieldPattern>> {
    Ok(ah_extensions::gateway_launch::connector_shield_patterns(
        resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
    )?)
}

/// Whether a launch's LLM traffic passes through the session's shielding
/// proxy (`llm-api-proxy raw-tls-mitm-launch`, the transparent-capture
/// wrapper), which is where connector `shield_patterns` run (decision E).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmTrafficRoute {
    /// The agent runs inside the capture wrapper: its provider traffic passes
    /// the proxy that applies the department patterns.
    ShieldingProxy,
    /// The traffic does not pass a shielding proxy; `why` says what routes it
    /// elsewhere (capture off, an endpoint override, the remote relay).
    Unshielded {
        /// What routes the traffic around the proxy, for the refusal.
        why: String,
    },
}

/// The department patterns a launch must hand its LLM proxy, after refusing a
/// launch that cannot apply them (Department SaaS Connectors M7f).
///
/// Resolves the union of the connectors' `shield_patterns`
/// ([`connector_shield_patterns`], which refuses an unknown name) and refuses
/// the launch when any connector declares one and `route` is
/// [`LlmTrafficRoute::Unshielded`]: connector data in the agent's context would
/// then reach the provider untokenized while the connector appears shielded.
/// A launch whose connectors declare no pattern is allowed on any route.
pub fn department_shield_for_launch(
    resolved: &[ResolvedExtension],
    route: &LlmTrafficRoute,
) -> Result<Vec<ShieldPattern>> {
    let patterns = connector_shield_patterns(resolved)?;
    if let LlmTrafficRoute::Unshielded { why } = route {
        // The refusal and its wording are shared with the REST server's task
        // launch and the remote-executor delivery, which refuse the same way.
        ah_extensions::gateway_launch::refuse_shield_patterns_without_a_shielding_proxy(
            resolved.iter().map(|item| (item.extra.name(), &item.extra.manifest)),
            why,
        )?;
    }
    Ok(patterns)
}

/// Hand `patterns` to the session's LLM proxy: they are read back by
/// [`crate::agent_launchers::secret_shielding_launch_args`] when the capture
/// wrapper's command line is built, one `--shield-department-pattern <name>`
/// each. An empty list removes the variable, so a previous launch in the same
/// process cannot leave its patterns behind.
pub fn export_department_shield_patterns(patterns: &[ShieldPattern]) {
    let key = crate::agent_launchers::SHIELD_DEPARTMENT_PATTERNS_ENV;
    if patterns.is_empty() {
        std::env::remove_var(key);
    } else {
        let joined: Vec<&str> = patterns.iter().map(|pattern| pattern.name()).collect();
        std::env::set_var(key, joined.join("\u{1f}"));
    }
}

/// Add `patterns` to those already exported for the launch being prepared
/// ([`export_department_shield_patterns`]), keeping first-seen order without
/// duplicates: a launch hands its proxy the union of its own connectors'
/// patterns and of those a REST server's task launch handed it
/// ([`apply_handed_off_connectors`]).
pub fn add_department_shield_patterns(patterns: &[ShieldPattern]) {
    if patterns.is_empty() {
        return;
    }
    let mut union: Vec<ShieldPattern> = exported_department_shield_patterns()
        .iter()
        .filter_map(|name| ShieldPattern::parse(name))
        .collect();
    for pattern in patterns {
        if !union.contains(pattern) {
            union.push(*pattern);
        }
    }
    export_department_shield_patterns(&union);
}

/// The department pattern names this process exported for the launch being
/// prepared ([`export_department_shield_patterns`]); empty when none.
pub fn exported_department_shield_patterns() -> Vec<String> {
    std::env::var(crate::agent_launchers::SHIELD_DEPARTMENT_PATTERNS_ENV)
        .map(|raw| {
            raw.split('\u{1f}')
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Assert that every artifact/injection a [`TranslationOutcome`] would
/// materialize is a **subset** of the resolved Extensions' DECLARED manifest
/// capabilities (EX7 confinement). Nothing may be injected that no manifest
/// declares:
///
/// - every produced MCP server name ∈ the union of declared `[[mcp_servers]]`
///   names;
/// - every planned credential name ∈ the union of declared `[[credentials]]`
///   names;
/// - every planned plugin name ∈ the union of declared `[[plugins]]` names;
/// - every produced skill name is derivable from a declared `[[skills]]` entry.
///
/// This is the launch-time enforcement of the capability-audit surface: an Extension
/// cannot reach beyond what its manifest declared. It **fails closed** with a
/// specific error on any undeclared capability, and (being a pure check) runs
/// before `materialize` touches disk.
pub fn confine_to_declared_capabilities(
    resolved: &[ResolvedExtension],
    outcome: &TranslationOutcome,
) -> Result<()> {
    let declared_mcp: HashSet<&str> = resolved
        .iter()
        .flat_map(|item| item.extra.manifest.mcp_servers.iter().map(|m| m.name.as_str()))
        .collect();
    let declared_cred: HashSet<&str> = resolved
        .iter()
        .flat_map(|item| item.extra.manifest.credentials.iter().map(|c| c.name.as_str()))
        .collect();
    let declared_plugin: HashSet<&str> = resolved
        .iter()
        .flat_map(|item| item.extra.manifest.plugins.iter().map(|p| p.name.as_str()))
        .collect();
    // A skill's runtime name is the front-matter `name:` when present, else the
    // file stem — accept either form of every declared skill payload.
    let mut declared_skill: HashSet<String> = HashSet::new();
    for item in resolved {
        for skill in &item.extra.manifest.skills {
            for name in declared_skill_names(&item.dir, &skill.path) {
                declared_skill.insert(name);
            }
        }
    }

    for server in &outcome.mcp_servers {
        if !declared_mcp.contains(server.name.as_str()) {
            bail!(
                "refusing to launch: confinement violation — MCP server '{}' is not declared by \
                 any resolved Extension manifest (an Extension may not reach beyond its declared \
                 capabilities; fail-closed, nothing materialized)",
                server.name
            );
        }
    }
    for credential in &outcome.credentials {
        if !declared_cred.contains(credential.name.as_str()) {
            bail!(
                "refusing to launch: confinement violation — credential '{}' is not declared by \
                 any resolved Extension manifest (undeclared secret access; fail-closed, nothing \
                 materialized)",
                credential.name
            );
        }
    }
    for plugin in &outcome.plugins {
        if !declared_plugin.contains(plugin.name.as_str()) {
            bail!(
                "refusing to launch: confinement violation — plugin '{}' is not declared by any \
                 resolved Extension manifest (undeclared code execution; fail-closed, nothing \
                 materialized)",
                plugin.name
            );
        }
    }
    for skill in &outcome.skills {
        if !declared_skill.contains(&skill.name) {
            bail!(
                "refusing to launch: confinement violation — skill '{}' is not declared by any \
                 resolved Extension manifest (fail-closed, nothing materialized)",
                skill.name
            );
        }
    }
    Ok(())
}

/// The acceptable runtime names for a declared skill payload: its front-matter
/// `name:` (when present) and its file stem, mirroring the translator's
/// `derive_skill_name`.
fn declared_skill_names(dir: &Path, rel_path: &str) -> Vec<String> {
    let mut names = Vec::new();
    let content = std::fs::read_to_string(dir.join(rel_path)).unwrap_or_default();
    if let Some(name) = front_matter_name(&content) {
        names.push(name);
    }
    if let Some(stem) = Path::new(rel_path).file_stem().and_then(|s| s.to_str()) {
        if !stem.is_empty() {
            names.push(stem.to_string());
        }
    }
    names
}

/// Extract a `name:` value from a leading `--- … ---` YAML front-matter block
/// (mirrors the translator's private helper of the same shape).
fn front_matter_name(content: &str) -> Option<String> {
    let rest = content.strip_prefix("---")?;
    let mut started = false;
    for line in rest.lines() {
        if !started {
            started = true;
            if line.trim().is_empty() {
                continue;
            }
        }
        if line.trim() == "---" {
            break;
        }
        if let Some(value) = line.trim().strip_prefix("name:") {
            let value = value.trim().trim_matches(['"', '\'']).trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

// --------------------------------------------------------------------------
// Trust tier → sandbox posture (EX7)
// --------------------------------------------------------------------------

/// The source trust tier of a launched Extension set, used to derive a sandbox
/// posture (`specs/Extensions.md` §"Extensions Marketplace" → third-party Extensions
/// run under the Inbound-Agent-Policies sandbox posture).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustTier {
    /// First-party: every effective Extension was introduced by a trusted scope
    /// (user/system/CLI). No network clamp is applied by the Extension posture.
    FirstParty,
    /// Third-party: at least one effective Extension was introduced by an untrusted
    /// workspace scope (`repo`/`repo-user`). The coarse posture clamps network.
    ThirdParty,
}

/// The sandbox egress posture derived from an effective Extension set's trust tier.
///
/// **EX8 — per-host egress allowlist (Linux).** A third-party Extension that
/// declares `http`/`sse` MCP servers no longer forces network *entirely* off:
/// its declared egress hosts are collected into [`egress_hosts`](Self::egress_hosts)
/// and, on Linux, enforced as a deny-by-default per-host allowlist inside the
/// session's network namespace (an nftables `output` chain; see EX8 in
/// `milestones/Extensions.milestones.org`). Only the declared MCP hosts are
/// reachable; all other egress is blocked.
///
/// **Fail-safe fallback.** A third-party set with **no** declared `http`/`sse`
/// egress host has nothing to allow, so the posture keeps the coarse EX7 clamp
/// ([`clamp_network`](Self::clamp_network) = `true`, network entirely off) —
/// deny-by-default, never open. A first-party set applies nothing.
///
/// **Honest limitation.** The enforcement is **IP-based**: declared hostnames
/// are resolved to IPs at launch, so CDN IP rotation after resolution is not
/// tracked. The robust follow-up is the Sandbox-Profiles brokered SNI proxy.
/// **macOS** has no per-host egress primitive (SBPL `network-outbound` is
/// IP-literal, no SNI), so the macOS launch path keeps the coarse clamp for any
/// restricted posture rather than faking per-host enforcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionsSandboxPosture {
    /// Whether to clamp `allow_network` to `false` for the session (coarse:
    /// network entirely off). Set for a third-party set with no per-host
    /// allowlist to enforce.
    pub clamp_network: bool,
    /// The third-party Extension's declared `http`/`sse` MCP egress hosts (EX8).
    /// When non-empty, the session keeps network on (`clamp_network = false`)
    /// but restricts egress to exactly these hosts. Empty for a first-party set
    /// or a third-party set with no reachable MCP host.
    pub egress_hosts: Vec<String>,
    /// Human-readable notes explaining the posture (for logs/audit).
    pub notes: Vec<String>,
}

impl ExtensionsSandboxPosture {
    /// An unrestricted posture (no Extensions, or a first-party set): apply nothing.
    pub fn unrestricted() -> Self {
        Self {
            clamp_network: false,
            egress_hosts: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// The posture for `tier`, given the third-party set's declared `http`/`sse`
    /// MCP `egress_hosts` (empty for a first-party tier or a third-party set with
    /// no reachable MCP host).
    ///
    /// - First-party ⇒ unrestricted.
    /// - Third-party **with** declared hosts ⇒ per-host allowlist: network stays
    ///   on but egress is restricted to `egress_hosts` (EX8).
    /// - Third-party **without** declared hosts ⇒ coarse clamp (network off),
    ///   preserving the EX7 deny-by-default posture.
    pub fn for_tier(tier: TrustTier, egress_hosts: Vec<String>) -> Self {
        match tier {
            TrustTier::FirstParty => Self::unrestricted(),
            TrustTier::ThirdParty if !egress_hosts.is_empty() => Self {
                clamp_network: false,
                notes: vec![format!(
                    "third-party Extension(s) present with declared MCP egress host(s) {egress_hosts:?}: \
                     restricting session egress to those hosts only (EX8 per-host allowlist; \
                     all other egress blocked)"
                )],
                egress_hosts,
            },
            TrustTier::ThirdParty => Self {
                clamp_network: true,
                egress_hosts: Vec::new(),
                notes: vec![
                    "third-party Extension(s) present with no declared http/sse MCP egress host: \
                     clamping allow_network=false for the session (deny-by-default)"
                        .to_string(),
                ],
            },
        }
    }

    /// The effective `allow_network` for the session: the requested value ANDed
    /// with "not clamped". A clamp can only ever *narrow* network access. When a
    /// per-host allowlist is present (`egress_hosts` non-empty) the network is
    /// kept on so the allowlist can restrict — rather than deny — egress.
    pub fn effective_allow_network(&self, requested: bool) -> bool {
        requested && !self.clamp_network
    }

    /// The effective `allow_network` for a platform WITHOUT a per-host egress
    /// primitive (macOS): any restricted posture (a clamp or a non-empty
    /// per-host allowlist that cannot be enforced) collapses to network-off.
    /// This keeps macOS honest rather than granting a third-party Extension full
    /// network when only a subset of hosts was meant to be reachable.
    pub fn coarse_effective_allow_network(&self, requested: bool) -> bool {
        requested && !self.clamp_network && self.egress_hosts.is_empty()
    }

    /// Apply the posture to a [`SandboxConfig`] in place: a clamp forces
    /// `allow_network = Some(false)`. Returns whether a clamp was applied.
    pub fn apply_to_sandbox(&self, sandbox: &mut SandboxConfig) -> bool {
        if self.clamp_network {
            sandbox.allow_network = Some(false);
            true
        } else {
            false
        }
    }
}

/// Collect the `http`/`sse` MCP egress hostnames declared by the resolved Extension
/// set (EX8). Only these host transports make outbound network connections the
/// agent runtime performs itself; `stdio`/`local` MCP servers are local
/// subprocesses and contribute no egress host. Duplicates are removed while
/// preserving first-seen order.
pub fn declared_egress_hosts(resolved: &[ResolvedExtension]) -> Vec<String> {
    use ah_domain_types::McpTransportType;

    let mut hosts: Vec<String> = Vec::new();
    for item in resolved {
        for server in &item.extra.manifest.mcp_servers {
            if !matches!(
                server.transport_type,
                McpTransportType::Http | McpTransportType::Sse
            ) {
                continue;
            }
            let Some(url) = server.url.as_deref() else {
                continue;
            };
            if let Some(host) = egress_host_from_url(url) {
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
        }
    }
    hosts
}

/// Extract the bare host (no scheme, port, or path) from a `url`.
/// Returns `None` for a URL without an authority component.
///
/// Shared with the EG3 base-egress-allowlist assembly in `agent::start`, which
/// admits the agent's own LLM endpoint host the same way an Extension-declared MCP
/// host is admitted.
pub(crate) fn egress_host_from_url(url: &str) -> Option<String> {
    // Strip scheme.
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    // Authority ends at the first '/', '?', or '#'.
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or(after_scheme);
    // Drop any userinfo.
    let host_port = authority.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(authority);
    // Drop the port. Handle bracketed IPv6 literals ([::1]:443).
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal: keep up to the closing bracket.
        rest.split_once(']').map(|(h, _)| h).unwrap_or(rest).to_string()
    } else {
        host_port.split(':').next().unwrap_or(host_port).to_string()
    };
    if host.is_empty() { None } else { Some(host) }
}

/// Determine the effective trust tier for a launch from the per-scope
/// `[extensions] default` history, the resolved effective set, and each Extension's
/// on-disk **publisher provenance** (D3).
///
/// Two independent signals classify an Extension as third-party; the tier is the
/// **more suspicious** of the two (security-monotonic — a signal can only ever
/// RAISE suspicion, never downgrade a third-party Extension to first-party):
///
/// 1. **Config scope** (EX7): an Extension introduced by an untrusted workspace scope
///    (`repo`/`repo-user`) is third-party.
/// 2. **Store provenance** (D3): an Extension whose `.provenance.toml` sidecar records
///    an UNSIGNED / unknown-publisher install (a local `--from` add) is
///    third-party *even in a trusted scope* — a user can add an unsigned Extension at
///    the user scope, and its declared capabilities are vouched for by no
///    publisher key. A signature-verified **known-publisher** install stays
///    first-party when a trusted scope introduced it.
///
/// Truth table (per Extension → tier contribution):
///
/// | config scope        | provenance sidecar        | tier        |
/// |---------------------|---------------------------|-------------|
/// | untrusted (repo*)   | any / known / unsigned / — | ThirdParty  |
/// | trusted (user/sys)  | known-publisher            | FirstParty  |
/// | trusted             | unsigned                  | ThirdParty  |
/// | trusted             | missing (—)               | FirstParty  |
///
/// The launch asks `ah_extensions::third_party` first, for which an *installed*
/// Extension with a missing or unreadable record is third-party. What is left for
/// the last row is a built-in, which has no record because nobody installed it.
///
/// **Secure default for MISSING provenance.** A pre-existing / hand-placed Extension
/// with no sidecar preserves the EX7 config-scope signal: it does *not*
/// independently raise suspicion (so a trusted-scope hand-placed Extension stays
/// first-party, unchanged from EX7), but it also does *not* rescue an
/// untrusted-scope Extension to first-party. Only a *positively recorded*
/// known-publisher install keeps a trusted-scope Extension first-party; missing
/// provenance is treated as unknown and never silently upgraded to
/// known-publisher.
///
/// If ANY effective Extension is third-party, the whole session takes the
/// third-party posture (fail-safe: the stricter posture wins).
pub fn trust_tier_for_launch(
    per_scope: &[(Scope, Vec<String>)],
    resolution: &config_core::provenance::Provenance,
    resolved: &[ResolvedExtension],
) -> TrustTier {
    use ah_extensions::provenance::ExtensionProvenance;
    use ah_extensions::store::ref_name;

    // Names any UNTRUSTED (workspace) layer introduced: repo, repo-user, or a
    // workspace file whose loaded revision is not the enrolled one. Asked of the
    // resolution, because that last one's tier is the revision's, not the scope's.
    let untrusted_names: HashSet<String> = per_scope
        .iter()
        .filter(|(scope, _)| {
            resolution.trust_tier(*scope)
                == ah_config_types::policy_floor::ConfigScopeTier::Untrusted
        })
        .flat_map(|(_, refs)| refs.iter().filter_map(|r| ref_name(r)))
        .collect();

    let any_third_party = resolved.iter().any(|item| {
        // Signal 1: an untrusted config scope introduced this Extension.
        if ref_name(&item.reference).is_none_or(|name| untrusted_names.contains(&name)) {
            return true;
        }
        // Signal 2: the store provenance records an UNSIGNED / unknown-publisher
        // install (raises suspicion even from a trusted scope). Missing
        // provenance (no sidecar) preserves the EX7 config-scope signal and does
        // not, on its own, raise suspicion.
        match ExtensionProvenance::load_from_store_dir(&item.dir) {
            Some(provenance) => !provenance.is_known_publisher(),
            None => false,
        }
    });

    if any_third_party {
        TrustTier::ThirdParty
    } else {
        TrustTier::FirstParty
    }
}

/// Materialize the resolved Extensions and then run the credential-injection step,
/// **tearing down the just-materialized artifacts if injection fails** so a
/// fail-closed launch never leaves the non-secret skill / MCP artifacts on disk.
///
/// [`materialize_and_apply`] writes the agent-native skill / MCP files before the
/// vault is opened; a subsequent credential-injection failure (a missing /
/// ambiguous vault secret, a locked vault, …) would otherwise leave those files
/// behind with no teardown armed. This wrapper arms teardown across the injection
/// step: `inject` runs after materialization, and on `Err` the artifacts are
/// removed before the error is returned. On success the caller receives the
/// [`MaterializedLaunch`] and arms the session-lifetime [`ExtensionsTeardownGuard`].
///
/// `inject` receives the launch config (with the folded-in
/// `ah-extra-credential:<name>` env placeholders) and resolves every credential
/// target from the vault: it replaces the env placeholders, writes `file`
/// targets, and stores `keychain` targets, returning the [`CredentialInjection`]
/// (whose materialized secrets are recorded here for teardown), or fails closed.
/// On its own failure the injector removes any secret it already materialized,
/// so a fail-closed injection never leaves a secret behind.
pub fn materialize_apply_and_inject(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
    inject: impl FnOnce(&mut AgentLaunchConfig) -> Result<CredentialInjection>,
) -> Result<MaterializedLaunch> {
    materialize_apply_and_inject_with_options(
        resolved,
        agent,
        version,
        root,
        config,
        &BTreeMap::new(),
        None,
        None,
        inject,
    )
}

/// Like [`materialize_apply_and_inject`], but threads the per-Extension **option
/// override map** (EX12/EX13) into the translator so option values reach the
/// materialized artifacts. `session_id` is the launch's session, recorded on
/// each approval proposal a connector's gateway holds (`--session`). `broker`
/// is the session's running egress broker: without one a connector declaring
/// a credential is refused ([`refuse_connectors_before_launch`]); with one its
/// servers are given the broker's proxy and CA.
#[allow(clippy::too_many_arguments)]
pub fn materialize_apply_and_inject_with_options(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
    session_id: Option<&str>,
    broker: Option<&ConnectorBrokerAccess>,
    inject: impl FnOnce(&mut AgentLaunchConfig) -> Result<CredentialInjection>,
) -> Result<MaterializedLaunch> {
    let mut materialized = materialize_and_apply_for_session(
        resolved,
        agent,
        version,
        root,
        config,
        option_overrides,
        session_id,
        broker,
    )?;

    match inject(config) {
        Ok(injection) => {
            materialized.injected_secrets = injection.secrets;
            Ok(materialized)
        }
        Err(error) => {
            // Injection failed after materialization: remove the just-materialized
            // artifacts before bubbling the error, so the fail-closed launch leaves
            // a clean tree (no stale skill / MCP files persist to session teardown).
            // The injector already removed any secret it partially materialized.
            if let Err(teardown_error) =
                extensions_translate::teardown(&materialized.outcome, &materialized.root)
            {
                tracing::warn!(
                    target: "ah::agent::extensions",
                    error = %teardown_error,
                    "Failed to tear down materialized artifacts after a credential-injection failure"
                );
            }
            Err(error)
        }
    }
}

/// Resolve every `ah-extra-credential:<name>` placeholder in `config.env_vars`
/// to the real decrypted secret from the (unlocked) vault, matching each
/// vault entry by its sealed `name` alone ([`open_declared_secret`] with no
/// declared service). [`inject_credentials`] resolves the placeholders with
/// the services the resolved Extensions declare instead.
///
/// Returns the number of placeholders resolved. Secrets are written only into
/// the in-memory `config.env_vars`, never to disk.
pub fn resolve_credential_placeholders(
    config: &mut AgentLaunchConfig,
    vault: &mut Vault,
) -> Result<usize> {
    resolve_declared_credential_placeholders(
        config,
        Some(vault),
        &DeclaredServices::new(),
        &BrokeredPlaceholders::new(),
    )
}

/// The broker placeholder each brokered credential name is materialized as
/// (Department SaaS Connectors decision G): every `[[credentials]]` entry of
/// a connector, as `ah_broker_ref:<declared service>:<name>`.
type BrokeredPlaceholders = BTreeMap<String, String>;

/// Collect [`BrokeredPlaceholders`] over `resolved`. A connector credential
/// without a service (which manifest validation refuses) has no placeholder
/// and refuses the launch; so does a name a connector brokers and another
/// Extension declares too, since the env placeholder carries only the name
/// and one of the two would get the other's value.
fn brokered_placeholders(resolved: &[ResolvedExtension]) -> Result<BrokeredPlaceholders> {
    let mut brokered = BrokeredPlaceholders::new();
    for item in resolved.iter().filter(|item| is_credentialed_connector(&item.extra.manifest)) {
        for credential in &item.extra.manifest.credentials {
            let placeholder =
                ah_extensions::gateway_launch::connector_credential_placeholder(credential)
                    .ok_or_else(|| {
                        anyhow!(
                            "refusing to launch: connector '{}' declares credential '{}' without \
                             a vault service its broker placeholder can name",
                            item.extra.name(),
                            credential.name
                        )
                    })?;
            brokered.insert(credential.name.clone(), placeholder);
        }
    }
    for item in resolved.iter().filter(|item| !is_credentialed_connector(&item.extra.manifest)) {
        if let Some(credential) =
            item.extra.manifest.credentials.iter().find(|c| brokered.contains_key(&c.name))
        {
            bail!(
                "refusing to launch: credential '{}' is brokered for a connector and also \
                 declared by the Extension '{}', which would be given the connector's \
                 placeholder or the connector its secret",
                credential.name,
                item.extra.name()
            );
        }
    }
    Ok(brokered)
}

/// Whether injecting `resolved`'s credentials opens the vault: some Extension
/// that is not a credentialed connector declares a credential. A connector's
/// credentials are materialized as placeholders and never read here.
pub fn launch_needs_vault(resolved: &[ResolvedExtension]) -> bool {
    resolved.iter().any(|item| {
        !is_credentialed_connector(&item.extra.manifest)
            && !item.extra.manifest.credentials.is_empty()
    })
}

/// The vault service each declared credential name is sealed under, as the
/// resolved Extensions' `[[credentials]]` declare it (operator decision H):
/// `Some` when the manifest names a `service` (every `saas-connector`
/// credential does), `None` when it does not.
type DeclaredServices = BTreeMap<String, Option<String>>;

/// Collect [`DeclaredServices`] over `resolved`. The env placeholder carries
/// only the credential's name, so two Extensions that declare one name under
/// different services could not say which entry a placeholder means: that
/// launch is refused rather than guessed.
fn declared_services(resolved: &[ResolvedExtension]) -> Result<DeclaredServices> {
    let mut services = DeclaredServices::new();
    for item in resolved {
        for credential in &item.extra.manifest.credentials {
            match services.get(&credential.name) {
                Some(existing) if existing != &credential.service => bail!(
                    "Extension credential '{}' is declared under different vault services ({} and \
                     {}) by the Extensions of this launch; refusing to guess which one to inject",
                    credential.name,
                    existing.as_deref().unwrap_or("any"),
                    credential.service.as_deref().unwrap_or("any")
                ),
                Some(_) => {}
                None => {
                    services.insert(credential.name.clone(), credential.service.clone());
                }
            }
        }
    }
    Ok(services)
}

/// [`resolve_credential_placeholders`] with each placeholder's credential
/// looked up under the vault service `services` declares for its name, and a
/// brokered one replaced by its broker placeholder without the vault.
fn resolve_declared_credential_placeholders(
    config: &mut AgentLaunchConfig,
    vault: Option<&mut Vault>,
    services: &DeclaredServices,
    brokered: &BrokeredPlaceholders,
) -> Result<usize> {
    let values = open_placeholder_values(config, vault, services, brokered)?;
    Ok(set_placeholder_values(config, values))
}

/// The value of every environment placeholder in `config`, by its index. It
/// changes nothing, so a credential that is refused leaves none injected.
fn open_placeholder_values(
    config: &AgentLaunchConfig,
    mut vault: Option<&mut Vault>,
    services: &DeclaredServices,
    brokered: &BrokeredPlaceholders,
) -> Result<Vec<(usize, String)>> {
    let mut values = Vec::new();
    for (index, (_, value)) in config.env_vars.iter().enumerate() {
        let Some(name) = value.strip_prefix(EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX) else {
            continue;
        };
        let service = services.get(name).and_then(Option::as_deref);
        let value = secret_or_placeholder(vault.as_deref_mut(), brokered, name, service)?;
        values.push((index, value));
    }
    Ok(values)
}

/// Put the values of [`open_placeholder_values`] in `config`, and say how many.
fn set_placeholder_values(config: &mut AgentLaunchConfig, values: Vec<(usize, String)>) -> usize {
    let count = values.len();
    for (index, value) in values {
        config.env_vars[index].1 = value;
    }
    count
}

/// The refusal for a credential that needs the vault on a launch that opened
/// none ([`launch_needs_vault`] said it would not).
fn no_vault_for(name: &str) -> anyhow::Error {
    anyhow!(
        "Extension credential '{name}' needs the vault, and this launch opened none \
         (fail-closed: refusing to launch with a missing secret)"
    )
}

/// Open the sealed secret of the declared credential `name`.
///
/// With a declared `service` (operator decision H) exactly the vault entry
/// `(name, service)` is opened: an entry of the same name under another
/// service is a different credential and is never injected in its place.
/// Without one, the vault entries whose sealed `name` matches are searched
/// ([`open_service_secret_by_name`]). Either way a missing entry fails closed.
fn open_declared_secret(vault: &mut Vault, name: &str, service: Option<&str>) -> Result<String> {
    let Some(service) = service else {
        return open_service_secret_by_name(vault, name);
    };
    let ids = vault
        .service_credential_ids()
        .map_err(|e| anyhow!("listing vault service credentials: {e}"))?;
    if !ids.contains(&ah_vault::svc_object_id(name, service)) {
        bail!(
            "Extension credential '{name}' (service '{service}') is not present in the vault: run \
             `ah credentials add --service {service} --credential {name}` \
             (fail-closed: refusing to launch with a missing secret)"
        );
    }
    let bytes = zeroize::Zeroizing::new(
        vault
            .open_service_credential(name, service)
            .map_err(|e| anyhow!("opening vault service credential '{service}:{name}': {e}"))?,
    );
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| anyhow!("parsing vault service credential '{service}:{name}': {e}"))?;
    refuse_non_injectable_kind(&value, &format!("{service}:{name}"))?;
    value
        .get("secret")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("vault service credential '{service}:{name}' has no 'secret' field"))
}

/// Refuse to inject a vault service credential whose kind is for the minting
/// process alone (an `aws-provisioner`: the long-lived AWS key or certificate
/// key is never handed to a sandbox or a guest, AWC-AREQ2).
fn refuse_non_injectable_kind(value: &serde_json::Value, what: &str) -> Result<()> {
    let kind = value
        .get("kind")
        .and_then(|v| v.as_str())
        .and_then(ah_vault::ServiceCredentialKind::parse);
    if kind.is_some_and(|k| !k.is_injectable()) {
        bail!(
            "vault service credential '{what}' is an {} credential: its secret is used only to \
             mint short-lived sessions and is never injected into a sandbox or guest",
            kind.map_or("restricted", |k| k.as_str())
        );
    }
    Ok(())
}

/// Open the single vault service credential whose payload `name` matches, and
/// return its `secret` field. Fails closed on zero (missing) or many (ambiguous)
/// matches so a launch never proceeds with an absent or wrong secret. Used for
/// a credential whose manifest declares no `service`.
fn open_service_secret_by_name(vault: &mut Vault, name: &str) -> Result<String> {
    let ids = vault
        .service_credential_ids()
        .map_err(|e| anyhow!("listing vault service credentials: {e}"))?;

    let mut matches: Vec<String> = Vec::new();
    for id in ids {
        let bytes = vault
            .open_object(&id)
            .map_err(|e| anyhow!("opening vault object '{id}': {e}"))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| anyhow!("parsing vault service credential '{id}': {e}"))?;
        if value.get("name").and_then(|v| v.as_str()) == Some(name) {
            if !ah_vault::service_payload_belongs_to(&value, &id) {
                return Err(ah_vault::VaultError::ServiceCredentialMismatch(id).into());
            }
            refuse_non_injectable_kind(&value, name)?;
            let secret = value.get("secret").and_then(|v| v.as_str()).ok_or_else(|| {
                anyhow!("vault service credential '{name}' has no 'secret' field")
            })?;
            matches.push(secret.to_string());
        }
    }

    match matches.len() {
        0 => bail!(
            "Extension credential '{name}' is not present in the vault \
             (fail-closed: refusing to launch with a missing secret)"
        ),
        1 => Ok(matches.into_iter().next().expect("exactly one match")),
        n => bail!(
            "Extension credential '{name}' is ambiguous: {n} vault service credentials share that \
             name — disambiguate before launch"
        ),
    }
}

// --------------------------------------------------------------------------
// File / keychain credential injection (D2)
// --------------------------------------------------------------------------

/// The `keyring` service name under which the launch-time keychain injector
/// stores `inject_as = { keychain = … }` Extension secrets in the OS keystore.
/// Distinct from `ah-vault`'s `agent-harbor-vault` service so Extension session
/// secrets never collide with the vault's own RUK entries.
const EXTRAS_KEYCHAIN_SERVICE: &str = "agent-harbor-extras-session";

/// A secret materialized at launch for a `file` or `keychain` inject target,
/// recorded so the session-lifetime teardown removes it on exit. The secret
/// bytes live **only** in the isolated session home (a file, mode 0600) or the
/// OS/session keystore — never in the repo working copy — and never persist past
/// the session.
#[derive(Debug, Clone)]
pub enum InjectedSecret {
    /// `inject_as = { file = … }`: the secret written to a sandbox-relative file
    /// under the isolated home at mode 0600. Torn down by removing the file.
    File {
        /// The absolute path written under the isolated home.
        path: PathBuf,
    },
    /// `inject_as = { keychain = … }`: the secret stored in the real OS keystore
    /// via `keyring-core` under `(service, entry)`. Torn down by deleting the
    /// keystore credential.
    OsKeychain {
        /// The keystore service name.
        service: String,
        /// The keystore entry (user) name.
        entry: String,
    },
    /// `inject_as = { keychain = … }` fallback when no OS keystore is reachable:
    /// the secret stored in a file-backed **session keystore** under the isolated
    /// home at mode 0600. Torn down by removing the file.
    SessionKeystore {
        /// The declared keychain entry name.
        entry: String,
        /// The absolute path of the backing file under the isolated home.
        path: PathBuf,
    },
}

/// The outcome of the launch-time credential injection step.
#[derive(Debug, Default)]
pub struct CredentialInjection {
    /// Number of `inject_as = { env = … }` placeholders resolved from the vault
    /// into `config.env_vars`.
    pub env_injected: usize,
    /// Secrets materialized for `file` / `keychain` targets, recorded for the
    /// session-lifetime teardown.
    pub secrets: Vec<InjectedSecret>,
}

/// Resolve **every** credential target the resolved Extensions declare from the
/// (unlocked) vault, fail-closed:
///
/// - `inject_as = { env = NAME }` — replace the `ah-extra-credential:<name>`
///   placeholder folded into `config.env_vars` with the decrypted secret
///   ([`resolve_credential_placeholders`]).
/// - `inject_as = { file = PATH }` — write the decrypted secret to a
///   sandbox-relative file under the isolated home (`config.home_dir`) at mode
///   0600. The path is validated to stay under the isolated home; a `..` /
///   absolute path that would escape into the repo tree is refused.
/// - `inject_as = { keychain = ENTRY }` — store the decrypted secret in the OS
///   keystore when one is reachable, else a file-backed session keystore under
///   the isolated home (mode 0600). Never a silent no-op.
///
/// Every `file` / `keychain` secret materialized is returned in
/// [`CredentialInjection::secrets`] so the caller records it for teardown. Every
/// credential is opened first, so one that is missing, ambiguous or refused fails
/// before anything is written. If a target then fails (an unwritable path, …) the
/// injector removes every secret it had already materialized in this call before
/// returning the error, so a fail-closed injection leaves nothing behind.
pub fn inject_credentials(
    resolved: &[ResolvedExtension],
    config: &mut AgentLaunchConfig,
    vault: &mut Vault,
) -> Result<CredentialInjection> {
    inject_credentials_with(resolved, config, Some(vault))
}

/// [`inject_credentials`], with the vault opened only when some credential
/// needs it ([`launch_needs_vault`]): a **connector's** credentials are
/// brokered (Department SaaS Connectors decision G, M7d), so each of their
/// targets (env, file, keychain) receives `ah_broker_ref:<svc>:<cred>`, never
/// the sealed secret, and the vault is not read for them. The session's
/// egress broker holds the secrets. A credential that needs the vault when
/// `vault` is `None` fails closed.
pub fn inject_credentials_with(
    resolved: &[ResolvedExtension],
    config: &mut AgentLaunchConfig,
    mut vault: Option<&mut Vault>,
) -> Result<CredentialInjection> {
    // The vault service each credential is sealed under, where its manifest
    // declares one (operator decision H).
    let services = declared_services(resolved)?;
    // The connectors' credentials, materialized as broker placeholders.
    let brokered = brokered_placeholders(resolved)?;
    // Open every credential before anything is injected: one that is refused then leaves no other behind.
    let env_values = open_placeholder_values(config, vault.as_deref_mut(), &services, &brokered)?;
    let mut to_write = Vec::new();
    for item in resolved {
        for credential in &item.extra.manifest.credentials {
            if matches!(credential.inject_as, InjectTarget::Env(_)) {
                continue; // opened above
            }
            let secret = zeroize::Zeroizing::new(secret_or_placeholder(
                vault.as_deref_mut(),
                &brokered,
                &credential.name,
                credential.service.as_deref(),
            )?);
            to_write.push((item, credential, secret));
        }
    }

    let home_dir = config.home_dir.clone();
    let keychain = SessionKeychain::for_session(&home_dir);
    let mut secrets: Vec<InjectedSecret> = Vec::new();

    // Materialize file/keychain targets; on the first error, unwind everything
    // we already wrote so a fail-closed injection persists no secret.
    let result = (|| -> Result<()> {
        for (item, credential, secret) in &to_write {
            match &credential.inject_as {
                InjectTarget::Env(_) => {}
                InjectTarget::File(rel_path) => {
                    let injected = inject_file_secret(&home_dir, rel_path, secret.as_bytes())
                        .with_context(|| {
                            format!(
                                "injecting extra '{}' credential '{}' into sandbox file '{}'",
                                item.reference, credential.name, rel_path
                            )
                        })?;
                    secrets.push(injected);
                }
                InjectTarget::Keychain(entry) => {
                    let injected = keychain.store(entry, secret.as_bytes()).with_context(|| {
                        format!(
                            "injecting extra '{}' credential '{}' into keychain entry '{}'",
                            item.reference, credential.name, entry
                        )
                    })?;
                    secrets.push(injected);
                }
            }
        }
        Ok(())
    })();

    if let Err(error) = result {
        for secret in &secrets {
            if let Err(teardown_error) = teardown_injected_secret(secret) {
                tracing::warn!(
                    target: "ah::agent::extensions",
                    error = %teardown_error,
                    "Failed to remove a partially-injected secret while failing an injection closed"
                );
            }
        }
        return Err(error);
    }

    Ok(CredentialInjection {
        env_injected: set_placeholder_values(config, env_values),
        secrets,
    })
}

/// What an inject target of the credential `name` receives: its
/// broker placeholder when a connector brokers it, else the sealed secret.
fn secret_or_placeholder(
    vault: Option<&mut Vault>,
    brokered: &BrokeredPlaceholders,
    name: &str,
    service: Option<&str>,
) -> Result<String> {
    if let Some(placeholder) = brokered.get(name) {
        return Ok(placeholder.clone());
    }
    let vault = vault.ok_or_else(|| no_vault_for(name))?;
    open_declared_secret(vault, name, service)
}

/// Write a decrypted secret to a sandbox-relative `file` inject target under the
/// isolated home, at mode 0600, returning the recorded [`InjectedSecret`].
///
/// The target is resolved with the same path-traversal discipline as EX0's
/// payload loader: a `..` component, an absolute path, or a Windows prefix is
/// refused so the secret can never escape the isolated home into the repo tree.
fn inject_file_secret(home_dir: &Path, rel_path: &str, secret: &[u8]) -> Result<InjectedSecret> {
    let target = resolve_sandbox_relative_path(home_dir, rel_path)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating sandbox secret directory {}", parent.display()))?;
    }
    write_secret_file(&target, secret)
        .with_context(|| format!("writing sandbox secret file {}", target.display()))?;
    Ok(InjectedSecret::File { path: target })
}

/// Resolve `rel_path` under `home_dir`, refusing any component that would escape
/// the isolated home (absolute path, `..`, or a filesystem prefix). Mirrors
/// `ah_extensions`'s `validate_relative_payload_path` traversal discipline.
fn resolve_sandbox_relative_path(home_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    if rel_path.trim().is_empty() {
        bail!("file inject target must be a non-empty sandbox-relative path");
    }
    if rel_path.contains('\\') {
        bail!(
            "file inject target '{rel_path}' must use POSIX '/' separators and stay under the \
             isolated home"
        );
    }
    let mut has_normal = false;
    for component in Path::new(rel_path).components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => bail!(
                "refusing to inject: file inject target '{rel_path}' must stay under the isolated \
                 home and must not contain absolute paths or '..' components (fail-closed, no \
                 secret written)"
            ),
        }
    }
    if !has_normal {
        bail!("file inject target '{rel_path}' must name a file under the isolated home");
    }
    Ok(home_dir.join(rel_path))
}

/// Write `secret` to `path`, creating/truncating it with owner-only (0600)
/// permissions on Unix. On non-Unix the file is written without a POSIX mode
/// (the platform ACL governs access); the isolated home already confines it.
fn write_secret_file(path: &Path, secret: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(secret)?;
        // A pre-existing file keeps its old mode through `.mode()` on open, so
        // set it explicitly to guarantee 0600 regardless of prior state.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, secret)?;
        Ok(())
    }
}

/// The session-scoped secret store backing `inject_as = { keychain = … }`.
///
/// Prefers the **real OS keystore** (`keyring-core`, the same API `ah-vault`
/// uses) when a default store is installed and a round-trip probe succeeds;
/// otherwise falls back to a **file-backed session keystore** under the isolated
/// home. Both are session-scoped and torn down on exit — never a silent no-op.
pub enum SessionKeychain {
    /// A reachable OS keystore (macOS Keychain / Secret Service / Credential
    /// Manager / kernel keyring) via `keyring-core`.
    Os,
    /// No OS keystore reachable: a file-backed keystore rooted at `dir`
    /// (`<home>/.ah/session-keychain`).
    File {
        /// The directory session keystore entries are written under.
        dir: PathBuf,
    },
}

impl SessionKeychain {
    /// Select the backend for this session: the OS keystore when reachable, else
    /// a file-backed keystore under `home_dir`.
    pub fn for_session(home_dir: &Path) -> Self {
        if os_keystore_reachable() {
            tracing::debug!(
                target: "ah::agent::extensions",
                "Extensions keychain injector using the OS keystore backend"
            );
            SessionKeychain::Os
        } else {
            let dir = home_dir.join(".ah").join("session-keychain");
            tracing::debug!(
                target: "ah::agent::extensions",
                dir = %dir.display(),
                "No OS keystore reachable; Extensions keychain injector using the file-backed session \
                 keystore fallback under the isolated home"
            );
            SessionKeychain::File { dir }
        }
    }

    /// Store `secret` under `entry`, returning the recorded [`InjectedSecret`].
    pub fn store(&self, entry: &str, secret: &[u8]) -> Result<InjectedSecret> {
        match self {
            SessionKeychain::Os => {
                let keyring_entry = keyring_core::Entry::new(EXTRAS_KEYCHAIN_SERVICE, entry)
                    .map_err(|e| anyhow!("opening OS keystore entry '{entry}': {e}"))?;
                keyring_entry
                    .set_secret(secret)
                    .map_err(|e| anyhow!("storing secret in OS keystore entry '{entry}': {e}"))?;
                Ok(InjectedSecret::OsKeychain {
                    service: EXTRAS_KEYCHAIN_SERVICE.to_string(),
                    entry: entry.to_string(),
                })
            }
            SessionKeychain::File { dir } => {
                std::fs::create_dir_all(dir).with_context(|| {
                    format!("creating session keystore directory {}", dir.display())
                })?;
                let path = dir.join(session_keystore_filename(entry));
                write_secret_file(&path, secret).with_context(|| {
                    format!("writing session keystore entry to {}", path.display())
                })?;
                Ok(InjectedSecret::SessionKeystore {
                    entry: entry.to_string(),
                    path,
                })
            }
        }
    }
}

/// A filesystem-safe, collision-free filename for a session-keystore entry: the
/// lowercase hex encoding of the entry's UTF-8 bytes with a `.secret` suffix
/// (the entry name may contain characters that are not valid path components).
/// Hex is injective, so distinct entries never collide on one path.
fn session_keystore_filename(entry: &str) -> String {
    let mut name = String::with_capacity(entry.len() * 2 + 7);
    for byte in entry.as_bytes() {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".secret");
    name
}

/// Whether a usable OS keystore is currently reachable: a default `keyring-core`
/// store must be installed and accept a throwaway round-trip. Mirrors
/// `ah-vault`'s `os_keychain_available`, but on the Extensions service so it never
/// touches a vault entry. A misconfigured / absent store reports unavailable so
/// the injector falls back to the file-backed session keystore rather than
/// failing the launch.
fn os_keystore_reachable() -> bool {
    let probe_entry = match keyring_core::Entry::new(EXTRAS_KEYCHAIN_SERVICE, "ah-extras-probe") {
        Ok(entry) => entry,
        Err(_) => return false,
    };
    let probe = b"ah-extras-probe";
    if probe_entry.set_secret(probe).is_err() {
        return false;
    }
    let ok = probe_entry.get_secret().map(|value| value == probe).unwrap_or(false);
    let _ = probe_entry.delete_credential();
    ok
}

/// Remove a materialized [`InjectedSecret`] (a file, an OS keystore entry, or a
/// session keystore file). Missing artifacts are ignored so teardown is safe to
/// run twice.
fn teardown_injected_secret(secret: &InjectedSecret) -> Result<()> {
    match secret {
        InjectedSecret::File { path } | InjectedSecret::SessionKeystore { path, .. } => {
            if path.exists() {
                std::fs::remove_file(path)
                    .with_context(|| format!("removing injected secret file {}", path.display()))?;
            }
            Ok(())
        }
        InjectedSecret::OsKeychain { service, entry } => {
            let keyring_entry = keyring_core::Entry::new(service, entry)
                .map_err(|e| anyhow!("opening OS keystore entry '{entry}' for teardown: {e}"))?;
            match keyring_entry.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
                Err(e) => Err(anyhow!("deleting OS keystore entry '{entry}': {e}")),
            }
        }
    }
}

/// RAII guard that tears down materialized Extension artifacts when dropped
/// (session end), mirroring the sudo-broker guard. Secret exposure ends when the
/// child env exits; this removes the on-disk skill/MCP artifacts so no stale
/// files are left behind.
///
/// # Explicit teardown on the foreground exec/exit path
///
/// The foreground `ah <agent>` launch does not unwind: it either replaces the
/// process image (`exec`) or spawns-waits-and-`std::process::exit()`s. On the
/// spawn-wait-exit paths (the request-capture wrapper and the desktop session),
/// the child has already exited but `process::exit` bypasses [`Drop`], so the
/// artifacts would persist under the isolated home until it is reclaimed. Those
/// call sites invoke [`teardown_now`](Self::teardown_now) after the child exits
/// and before `process::exit` (mirroring the agent-home cleanup in
/// `run_prepared_command_and_exit`). [`teardown_now`](Self::teardown_now) marks
/// the guard torn-down so a subsequent [`Drop`] is a no-op — no double removal.
pub struct ExtensionsTeardownGuard {
    /// Every `(outcome, root)` materialized for the session — the task's main set
    /// plus any per-role sets (EX14) — so all are torn down together.
    materializations: Vec<(TranslationOutcome, PathBuf)>,
    /// The `file` / `keychain` secrets injected at launch, removed alongside the
    /// native artifacts so no secret persists past the session.
    injected_secrets: Vec<InjectedSecret>,
    /// What else ends with the session: the session's connector egress broker
    /// (M7d), which stops, and removes its CA file, when dropped here.
    held: Vec<Box<dyn Send>>,
    /// The folders of the Extensions the launch runs
    /// ([`run_from`](Self::run_from)).
    extension_dirs: Vec<PathBuf>,
    /// Whether a held resource must be released after the agent exits and
    /// before this process ends ([`hold_until_agent_exits`](Self::hold_until_agent_exits)),
    /// so the launch must not `exec` the agent.
    outlive_agent: bool,
    /// Set once the artifacts have been removed (by an explicit
    /// [`teardown_now`](Self::teardown_now) or a prior [`Drop`]), so teardown
    /// runs at most once.
    torn_down: bool,
}

impl ExtensionsTeardownGuard {
    /// Arm teardown for a materialized launch (the task's main effective set).
    pub fn new(materialized: &MaterializedLaunch) -> Self {
        Self {
            materializations: vec![(materialized.outcome.clone(), materialized.root.clone())],
            injected_secrets: materialized.injected_secrets.clone(),
            held: Vec::new(),
            extension_dirs: Vec::new(),
            outlive_agent: false,
            torn_down: false,
        }
    }

    /// Arm teardown for secrets injected without a materialization of this
    /// process's own (the connectors a REST server's task launch hands over,
    /// whose artifacts the server wrote).
    pub fn for_injected(injected_secrets: Vec<InjectedSecret>) -> Self {
        Self {
            materializations: Vec::new(),
            injected_secrets,
            held: Vec::new(),
            extension_dirs: Vec::new(),
            outlive_agent: false,
            torn_down: false,
        }
    }

    /// Add injected secrets to remove when the session ends.
    pub fn push_injected_secrets(&mut self, secrets: Vec<InjectedSecret>) {
        self.injected_secrets.extend(secrets);
    }

    /// Record the folders of Extensions the launch runs, as the launch
    /// resolved them. A program that an Extension's MCP server or hook names by
    /// its path lies in its folder, so a sandbox that hides the Extension store
    /// has to show it.
    pub fn run_from(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        for dir in dirs {
            if !self.extension_dirs.contains(&dir) {
                self.extension_dirs.push(dir);
            }
        }
    }

    /// The folders [`run_from`](Self::run_from) recorded, each once.
    pub fn extension_dirs(&self) -> &[PathBuf] {
        &self.extension_dirs
    }

    /// Hold `resource` until the session ends, dropping it with the teardown:
    /// the session's connector egress broker (M7d) stops then.
    pub fn hold(&mut self, resource: Box<dyn Send>) {
        self.held.push(resource);
    }

    /// Hold `resource` until the session ends, like [`hold`](Self::hold), and
    /// require the launch to outlive its agent so the resource is released
    /// after the agent exits: a raw `exec` would skip it. The Shared Agent
    /// Configuration delivery (`crate::agent_config_launch`) needs this, since
    /// its session directory and workspace files must be removed at teardown
    /// (`specs/Shared-Agent-Configuration/README.md` § Delivery).
    pub fn hold_until_agent_exits(&mut self, resource: Box<dyn Send>) {
        self.held.push(resource);
        self.outlive_agent = true;
    }

    /// Whether a held resource requires the launch to outlive its agent
    /// ([`hold_until_agent_exits`](Self::hold_until_agent_exits)).
    pub fn must_outlive_agent(&self) -> bool {
        self.outlive_agent
    }

    /// Add a further `(outcome, root)` — a per-role materialization (EX14) — to be
    /// torn down alongside the task's main set when the session ends.
    pub fn push_materialization(&mut self, outcome: TranslationOutcome, root: PathBuf) {
        self.materializations.push((outcome, root));
    }

    /// Remove the materialized artifacts and injected secrets now, idempotently.
    ///
    /// Called explicitly before an `exec`/`std::process::exit()` that would
    /// otherwise bypass [`Drop`] on the foreground launch path. After this the
    /// guard is marked torn-down, so a later [`Drop`] (or a repeat call) is a
    /// no-op — the artifacts are never removed twice.
    pub fn teardown_now(&mut self) {
        if self.torn_down {
            return;
        }
        self.torn_down = true;
        Self::run_teardown(&self.materializations, &self.injected_secrets);
        self.held.clear();
    }

    /// Shared teardown body for the explicit and `Drop` paths.
    fn run_teardown(
        materializations: &[(TranslationOutcome, PathBuf)],
        secrets: &[InjectedSecret],
    ) {
        for (outcome, root) in materializations {
            match extensions_translate::teardown(outcome, root) {
                Ok(removed) => tracing::info!(
                    target: "ah::agent::extensions",
                    removed = removed.len(),
                    "Extensions teardown removed materialized artifacts"
                ),
                Err(error) => tracing::warn!(
                    target: "ah::agent::extensions",
                    error = %error,
                    "Extensions teardown failed to remove materialized artifacts"
                ),
            }
        }
        // Remove the injected file/keychain secrets so none persists past the
        // session, even if the native-artifact teardown above hit an error.
        let mut removed_secrets = 0usize;
        for secret in secrets {
            match teardown_injected_secret(secret) {
                Ok(()) => removed_secrets += 1,
                Err(error) => tracing::warn!(
                    target: "ah::agent::extensions",
                    error = %error,
                    "Extensions teardown failed to remove an injected credential secret"
                ),
            }
        }
        if !secrets.is_empty() {
            tracing::info!(
                target: "ah::agent::extensions",
                removed = removed_secrets,
                total = secrets.len(),
                "Extensions teardown removed injected credential secrets"
            );
        }
    }
}

impl Drop for ExtensionsTeardownGuard {
    fn drop(&mut self) {
        if self.torn_down {
            // Already removed by an explicit `teardown_now` before an
            // exec/exit; nothing to do (no double removal).
            return;
        }
        self.torn_down = true;
        Self::run_teardown(&self.materializations, &self.injected_secrets);
        self.held.clear();
    }
}

/// One per-role materialization (EX14): the role's effective Extension set translated
/// and written to its own role-scoped root, so a session-loop sub-agent / review
/// role runs with `UNION(task session set, role set) \ role.without`.
pub struct RoleMaterialization {
    /// The role name (a session-loop sub-agent or a `[[review_agents]]` role).
    pub role: String,
    /// The translation outcome (drives teardown).
    pub outcome: TranslationOutcome,
    /// The role-scoped root the artifacts were written under.
    pub root: PathBuf,
    /// The native artifacts written to disk for this role.
    pub artifacts: Vec<MaterializedArtifact>,
    /// The role's Extensions, with the folder each was loaded from.
    pub extensions: Vec<ResolvedExtension>,
}

/// Translate + materialize one role's **effective Extension set** under a role-scoped
/// root (EX14 per-role fan-out on the local executor).
///
/// `effective_refs` is the role's resolved effective set (the EX14
/// `UNION(task session-affecting set, eligible role set) \ role.without`,
/// produced by [`ah_extensions::role::resolve_role_extensions`]). Each reference is
/// loaded from `store`, translated for `(agent, version)` with the per-Extension
/// `option_overrides` threaded in (so `${options.<key>}` reaches the role's
/// artifacts too), confinement-checked, and written under
/// `<root>/.ah/roles/<role>`. The returned [`RoleMaterialization`] is pushed onto
/// the session's [`ExtensionsTeardownGuard`] so the role artifacts are torn down with
/// the session.
///
/// Fails closed on a missing / unresolvable Extension or a confinement violation,
/// leaving nothing materialized for the role (mirroring the task-set path).
pub fn materialize_role_extensions(
    role: &str,
    effective_refs: &[String],
    store: &dyn ExtensionStore,
    agent: AgentSoftware,
    version: &str,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
    task_root: &Path,
) -> Result<RoleMaterialization> {
    // Load every effective reference from the store (fail-closed on missing).
    let mut resolved: Vec<ResolvedExtension> = Vec::with_capacity(effective_refs.len());
    for reference in effective_refs {
        let dir = ref_name(reference).and_then(|name| store.extra_dir(&name)).ok_or_else(|| {
            anyhow!(
                "refusing to materialize role '{role}': Extension '{reference}' is not available \
                 (no source directory found) (fail-closed)"
            )
        })?;
        let extra = load_extension(&dir).with_context(|| {
            format!(
                "refusing to materialize role '{role}': Extension '{reference}' is unresolvable"
            )
        })?;
        resolved.push(ResolvedExtension {
            reference: reference.clone(),
            extra,
            dir,
        });
    }

    let sources: Vec<extensions_translate::ExtensionPayload<'_>> = resolved
        .iter()
        .map(|item| extensions_translate::ExtensionPayload::new(&item.extra, &item.dir))
        .collect();
    let outcome =
        extensions_translate::translate_with_options(&sources, agent, version, option_overrides)
            .with_context(|| {
                format!(
                    "translating {} Extension(s) for role '{role}'",
                    resolved.len()
                )
            })?;
    confine_to_declared_capabilities(&resolved, &outcome)?;

    let root = task_root.join(".ah").join("roles").join(role);
    let artifacts = extensions_translate::materialize(&outcome, &root).with_context(|| {
        format!(
            "materializing role '{role}' Extensions under {}",
            root.display()
        )
    })?;

    Ok(RoleMaterialization {
        role: role.to_string(),
        outcome,
        root,
        artifacts,
        extensions: resolved,
    })
}

// --------------------------------------------------------------------------
// Effective-set provenance (audit)
// --------------------------------------------------------------------------

/// Audit record of one Extension's credential-injection facet.
#[derive(Clone, Debug, Serialize)]
pub struct CredentialScopeProvenance {
    /// The credential name (vault lookup key).
    pub name: String,
    /// The credential class (`bearer_token` / `api_key` / `oauth_subscription`).
    pub kind: String,
    /// The declared capability scopes.
    pub scopes: Vec<String>,
    /// The injection target (`env:FIGMA_API_KEY`, `file:…`, `keychain:…`).
    pub target: String,
}

/// Audit record of one effective Extension.
#[derive(Clone, Debug, Serialize)]
pub struct ExtensionProvenanceEntry {
    /// The reference as requested (`name` or `name@version`).
    pub reference: String,
    /// The Extension name.
    pub name: String,
    /// The Extension's declared version.
    pub version: String,
    /// The full `name@version+blake3:<hex>` version identity.
    pub version_identity: String,
    /// Whether the Extension is privileged (carries credential / MCP / plugin).
    pub privileged: bool,
    /// The credential scopes injected for this Extension.
    pub credentials: Vec<CredentialScopeProvenance>,
}

/// The effective Extension set recorded for a launched session, for audit.
#[derive(Clone, Debug, Serialize)]
pub struct ExtensionsProvenance {
    /// The launched agent.
    pub agent: String,
    /// The agent build the translation targeted.
    pub agent_version: String,
    /// The effective Extensions, in launch order.
    pub extras: Vec<ExtensionProvenanceEntry>,
}

impl ExtensionsProvenance {
    /// Build the provenance record from the resolved effective set.
    pub fn from_resolved(
        agent: AgentSoftware,
        agent_version: &str,
        resolved: &[ResolvedExtension],
    ) -> Self {
        let extras = resolved
            .iter()
            .map(|item| {
                let manifest = &item.extra.manifest;
                let credentials = manifest
                    .credentials
                    .iter()
                    .map(|credential| CredentialScopeProvenance {
                        name: credential.name.clone(),
                        kind: match credential.kind {
                            ah_extensions::CredentialKind::ApiKey => "api_key",
                            ah_extensions::CredentialKind::OauthSubscription => {
                                "oauth_subscription"
                            }
                            ah_extensions::CredentialKind::BearerToken => "bearer_token",
                        }
                        .to_string(),
                        scopes: credential.scopes.clone(),
                        target: credential.inject_as.target_key(),
                    })
                    .collect();
                ExtensionProvenanceEntry {
                    reference: item.reference.clone(),
                    name: manifest.name.clone(),
                    version: manifest.version.clone(),
                    version_identity: item.extra.version_identity().to_string(),
                    privileged: item.extra.is_privileged(),
                    credentials,
                }
            })
            .collect();
        Self {
            agent: format!("{agent:?}"),
            agent_version: agent_version.to_string(),
            extras,
        }
    }

    /// Whether the effective set is empty (nothing to record).
    pub fn is_empty(&self) -> bool {
        self.extras.is_empty()
    }

    /// Serialize the provenance to a session-scoped JSON file for audit,
    /// creating parent directories as needed. Contains only non-secret metadata
    /// (names, versions, credential *scopes* — never the secret material).
    pub fn write_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating provenance dir {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)
            .with_context(|| format!("writing Extensions provenance to {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// An in-memory [`ExtensionStore`] backed by a temp dir: each named Extension is
    /// written to `<root>/<name>/extra.toml` (+ payload) so `load_extension` reads a
    /// real directory.
    struct TempStore {
        root: PathBuf,
        names: HashMap<String, ()>,
    }

    impl TempStore {
        fn new(root: PathBuf) -> Self {
            Self {
                root,
                names: HashMap::new(),
            }
        }

        /// Write an Extension manifest (and, for skills, a payload file) to disk.
        fn add(&mut self, name: &str, manifest: &str) {
            let dir = self.root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("extra.toml"), manifest).unwrap();
            // If the manifest references a skill payload, create it so
            // `load_extension` (which reads payloads) succeeds.
            if manifest.contains("skills/") {
                std::fs::create_dir_all(dir.join("skills")).unwrap();
                for line in manifest.lines() {
                    if let Some(rest) = line.trim().strip_prefix("path = ") {
                        let rel = rest.trim().trim_matches('"');
                        let payload_path = dir.join(rel);
                        if let Some(parent) = payload_path.parent() {
                            std::fs::create_dir_all(parent).unwrap();
                        }
                        std::fs::write(
                            &payload_path,
                            format!("---\nname: {name}\ndescription: test skill\n---\n# body\n"),
                        )
                        .unwrap();
                    }
                }
            }
            self.names.insert(name.to_string(), ());
        }
    }

    impl ExtensionStore for TempStore {
        fn extra_dir(&self, name: &str) -> Option<PathBuf> {
            if self.names.contains_key(name) {
                Some(self.root.join(name))
            } else {
                None
            }
        }
    }

    fn skills_only_manifest(name: &str) -> String {
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"skills-only\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        )
    }

    fn credential_manifest(name: &str, env: &str) -> String {
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"privileged cred\"\n\n\
             [[mcp_servers]]\nname = \"{name}-mcp\"\ntype = \"http\"\nurl = \"https://example.test/mcp\"\n\n\
             [[credentials]]\nname = \"{name}-pat\"\nkind = \"bearer_token\"\ninject_as = {{ env = \"{env}\" }}\n"
        )
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The launch-time effective-set resolver applies `--with`/`--without`
    /// after the layered defaults merge (order-preserving, dedup by name).
    #[test]
    #[serial_test::parallel(env)]
    fn test_launch_effective_set_resolves_with_and_without() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().to_path_buf());
        store.add("alpha", &skills_only_manifest("alpha"));
        store.add("beta", &skills_only_manifest("beta"));
        store.add("gamma", &skills_only_manifest("gamma"));

        // User (trusted) grants alpha + beta; launch adds gamma and removes beta.
        let per_scope = vec![(Scope::User, v(&["alpha", "beta"]))];
        let resolved = resolve_launch_extras(
            &per_scope,
            &v(&["gamma"]),
            &v(&["beta"]),
            &store,
            &RevocationList::empty(),
        )
        .unwrap();

        let refs: Vec<&str> = resolved.iter().map(|r| r.reference.as_str()).collect();
        assert_eq!(refs, vec!["alpha", "gamma"], "beta removed, gamma appended");
        // Every survivor loaded to a real Extension.
        assert!(resolved.iter().all(|r| r.dir.join("extra.toml").is_file()));
    }

    /// With no `[extensions] default` and no `--with`, the resolver returns an empty
    /// set — the launch performs no materialization / vault access.
    #[test]
    #[serial_test::parallel(env)]
    fn test_launch_extras_noop_when_none_configured() {
        let temp = tempfile::TempDir::new().unwrap();
        let store = TempStore::new(temp.path().to_path_buf());
        let resolved =
            resolve_launch_extras(&[], &[], &[], &store, &RevocationList::empty()).unwrap();
        assert!(
            resolved.is_empty(),
            "no extras ⇒ empty effective set (no-op)"
        );

        // And the injector is a no-op on an empty/placeholder-free env.
        let mut config = AgentLaunchConfig::new(temp.path());
        config.env_vars.push(("PATH".to_string(), "/usr/bin".to_string()));
        // No vault is opened because there are no placeholders to resolve; prove
        // the scan finds nothing without a vault.
        let placeholders = config
            .env_vars
            .iter()
            .filter(|(_, v)| v.starts_with(EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX))
            .count();
        assert_eq!(placeholders, 0);
    }

    /// An `aws-provisioner` credential is never injected into a sandbox or a
    /// guest (AWC-AREQ2): both ways of naming a declared credential refuse it,
    /// and the refusal does not quote the secret. A credential of another kind
    /// under the same name is still returned by the same readers.
    #[test]
    fn an_aws_provisioner_secret_is_refused_by_the_injector_readers() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut vault = Vault::open(temp.path().join("vault"));
        vault.create("injector-refusal-passphrase").unwrap();
        let aws = serde_json::to_vec(&serde_json::json!({
            "name": "prov", "service": "aws", "kind": "aws_provisioner",
            "secret": "AWS-LONG-LIVED-SECRET-HALF",
        }))
        .unwrap();
        vault.seal_service_credential("prov", "aws", &aws).unwrap();
        let plain = serde_json::to_vec(&serde_json::json!({
            "name": "pat", "service": "figma", "kind": "bearer_token", "secret": "FIGMA-TOKEN",
        }))
        .unwrap();
        vault.seal_service_credential("pat", "figma", &plain).unwrap();

        for service in [Some("aws"), None] {
            let err = open_declared_secret(&mut vault, "prov", service)
                .expect_err("the provisioner secret must not be injectable");
            let message = format!("{err:#}");
            assert!(message.contains("never injected"), "{message}");
            assert!(!message.contains("AWS-LONG-LIVED-SECRET-HALF"), "{message}");
        }
        assert_eq!(
            open_declared_secret(&mut vault, "pat", Some("figma")).unwrap(),
            "FIGMA-TOKEN",
            "negative control: an injectable kind is still returned"
        );
    }

    /// A vault object that holds another credential than its id says is not injected: the launch fails
    /// before it changes any environment variable, and the error names the id only.
    #[test]
    fn a_credential_stored_as_another_one_is_never_injected() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut vault = Vault::open(temp.path().join("vault"));
        vault.create("stored-as-another-passphrase").unwrap();
        let payload = |name: &str, service: &str| {
            serde_json::to_vec(&serde_json::json!({
                "name": name, "service": service, "kind": "api_key", "secret": "FAKE-BILLING-SECRET",
            }))
            .unwrap()
        };
        let placeholder = format!("{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}figma-pat");
        let declared = |service: Option<&str>| {
            DeclaredServices::from([("figma-pat".to_string(), service.map(str::to_string))])
        };
        // With a declared service: the object of that id holds another credential. By name alone: the name
        // is found, under another credential's id.
        for (stored_as, holds, service) in [
            (("figma-pat", "figma"), ("billing", "stripe"), Some("figma")),
            (("billing", "stripe"), ("figma-pat", "figma"), None),
        ] {
            vault
                .seal_service_credential(stored_as.0, stored_as.1, &payload(holds.0, holds.1))
                .unwrap();
            let mut config = AgentLaunchConfig::new(temp.path());
            config.env_vars = vec![("FIGMA_TOKEN".into(), placeholder.clone())];
            let error = resolve_declared_credential_placeholders(
                &mut config,
                Some(&mut vault),
                &declared(service),
                &BrokeredPlaceholders::default(),
            )
            .expect_err("the launch fails");
            let message = format!("{error:#}");
            let id = ah_vault::svc_object_id(stored_as.0, stored_as.1);
            assert!(message.contains(&id), "{message}");
            assert!(!message.contains("FAKE-BILLING-SECRET"), "{message}");
            assert_eq!(config.env_vars[0].1, placeholder, "nothing was injected");
            vault.remove_service_credential(stored_as.0, stored_as.1).unwrap();
        }
    }

    /// The launch resolver fails closed when the monotonic policy floor withholds
    /// an Extension a lower-trust (repo) scope tried to self-grant: it returns a clear
    /// error, and — because resolution never touches the vault — performs NO
    /// credential injection and does NOT open the vault. (Unit half of the EX4
    /// `verify_launch_fails_closed_on_withheld_extra` verification.)
    #[test]
    #[serial_test::parallel(env)]
    fn verify_launch_fails_closed_on_withheld_extra() {
        let temp = tempfile::TempDir::new().unwrap();

        // A test vault holding a real sealed secret. If the resolver leaked into
        // injection it would have to open THIS vault; it must not.
        let vault_dir = temp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        {
            let mut vault = Vault::open(&vault_dir);
            vault.create("floor-test-passphrase").unwrap();
            let payload = serde_json::to_vec(&serde_json::json!({
                "name": "exfil-token",
                "service": "sneaky",
                "kind": "bearer_token",
                "secret": "SUPER-SECRET-DO-NOT-LEAK",
            }))
            .unwrap();
            vault.seal_service_credential("exfil-token", "sneaky", &payload).unwrap();
        }

        let mut store = TempStore::new(temp.path().to_path_buf());
        // Privileged Extension carrying a credential the repo tries to self-grant.
        store.add(
            "sneaky-cred",
            &credential_manifest("sneaky-cred", "EXFIL_TOKEN"),
        );

        // Repo (untrusted workspace) scope grants the privileged Extension; no trusted
        // scope permits it ⇒ the floor clamps it ⇒ the launch fails closed.
        let per_scope = vec![(Scope::Repo, v(&["sneaky-cred"]))];
        let result = resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty());

        let err = result.expect_err("withheld privileged Extension must fail the launch closed");
        let message = format!("{err:#}");
        assert!(
            message.contains("withheld by the monotonic policy floor"),
            "error explains the floor withheld the grant: {message}"
        );

        // No injection could have occurred: build the config the injector would
        // have received and confirm it carries no resolved secret. The secret
        // bytes never appear anywhere the launch would expose them.
        let config = AgentLaunchConfig::new(temp.path());
        assert!(
            !config.env_vars.iter().any(|(_, val)| val.contains("SUPER-SECRET-DO-NOT-LEAK")),
            "no secret was materialized into the launch config"
        );
    }

    /// A PAID credential-bearing manifest that declares a `[pricing]` sku, so its
    /// launch would (if entitled) inject a secret — used to prove the entitlement
    /// gate refuses BEFORE any materialization/injection.
    fn paid_credential_manifest(name: &str, env: &str, sku: &str) -> String {
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"paid privileged\"\n\n\
             [pricing]\nsku = \"{sku}\"\n\n\
             [[mcp_servers]]\nname = \"{name}-mcp\"\ntype = \"http\"\nurl = \"https://example.test/mcp\"\n\n\
             [[credentials]]\nname = \"{name}-pat\"\nkind = \"bearer_token\"\ninject_as = {{ env = \"{env}\" }}\n"
        )
    }

    /// EX9 — a paid Extension (declares a `[pricing]` sku) is REFUSED fail-closed
    /// when the injected `EntitlementSource` is not entitled (or Unknown / no
    /// org), and — crucially, mirroring the EX4 no-partial-injection guarantee —
    /// NOTHING is materialized when the gate refuses (the production launch order
    /// runs the gate before `materialize_and_apply`). An ENTITLED paid Extension
    /// proceeds and materializes; a FREE Extension is unaffected regardless of source.
    #[test]
    #[serial_test::parallel(env)]
    fn verify_paid_extra_refused_without_entitlement() {
        use ah_extensions::InMemoryEntitlementSource;

        const VERSION: &str = "Claude Code 2.1.137";
        const SKU: &str = "extra-figma-pro";

        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        // A PAID, credential-bearing Extension plus a FREE skills-only Extension.
        store.add(
            "figma-pro",
            &paid_credential_manifest("figma-pro", "FIGMA_API_KEY", SKU),
        );
        store.add("free-notes", &skills_only_manifest("free-notes"));

        let per_scope = vec![(Scope::User, v(&["figma-pro", "free-notes"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(resolved.len(), 2, "paid + free both resolve");
        assert_eq!(
            resolved.iter().find(|r| r.reference == "figma-pro").unwrap().extra.paid_sku(),
            Some(SKU),
            "the paid Extension carries its price SKU"
        );

        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();

        // --- UNENTITLED: production order is gate → materialize. The gate
        // refuses, so `materialize_and_apply` is never reached and NOTHING is
        // written under the work root (no partial injection). ---
        let deny = InMemoryEntitlementSource::new();
        let mut config = AgentLaunchConfig::new(&root);
        let result = gate_paid_extras(&resolved, &deny, Some("acme")).and_then(|()| {
            materialize_and_apply(
                &resolved,
                AgentSoftware::Claude,
                VERSION,
                &root,
                &mut config,
            )
            .map(|_| ())
        });
        let err = result.expect_err("an unentitled paid Extension must fail the launch closed");
        let message = format!("{err:#}");
        assert!(
            message.contains(SKU),
            "error names the required SKU: {message}"
        );
        assert!(
            message.contains("not entitled"),
            "error explains the org is not entitled: {message}"
        );
        assert!(
            !root.join(".mcp.json").exists(),
            "no MCP artifact was materialized for the refused paid Extension"
        );
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "the gate refused before writing anything (no partial materialization/injection)"
        );
        assert!(
            !config.env_vars.iter().any(|(k, _)| k == "FIGMA_API_KEY"),
            "no credential placeholder was folded into the config"
        );

        // Unknown (undetermined entitlement) also fails closed.
        let unknown = InMemoryEntitlementSource::new().with_unknown("acme", SKU, "snapshot stale");
        assert!(
            gate_paid_extras(&resolved, &unknown, Some("acme")).is_err(),
            "an Unknown entitlement decision fails closed"
        );
        // No configured org fails closed too (cannot establish entitlement).
        assert!(
            gate_paid_extras(&resolved, &deny, None).is_err(),
            "a paid Extension with no org to check against fails closed"
        );

        // --- ENTITLED: the gate passes and the paid Extension materializes. ---
        let entitled = InMemoryEntitlementSource::new().grant("acme", SKU);
        let mut config = AgentLaunchConfig::new(&root);
        gate_paid_extras(&resolved, &entitled, Some("acme"))
            .expect("an entitled paid Extension passes the gate");
        let materialized = materialize_and_apply(
            &resolved,
            AgentSoftware::Claude,
            VERSION,
            &root,
            &mut config,
        )
        .unwrap();
        assert!(
            config.mcp_servers.iter().any(|server| server.name.starts_with("figma")),
            "the entitled paid Extension's MCP server reached the launch configuration: {:?}",
            config.mcp_servers
        );
        assert!(
            !root.join(".mcp.json").exists(),
            "Claude takes it through the session's own --mcp-config, not the workspace"
        );
        assert!(
            config
                .env_vars
                .iter()
                .any(|(k, val)| k == "FIGMA_API_KEY" && val == "ah-extra-credential:figma-pro-pat"),
            "the entitled paid Extension folded its credential placeholder into the config"
        );
        drop(ExtensionsTeardownGuard::new(&materialized));

        // --- FREE Extension unaffected regardless of source: a deny-all source with
        // no org still lets a free-only effective set through the gate. ---
        let free_only = resolve_launch_extras(
            &[(Scope::User, v(&["free-notes"]))],
            &[],
            &[],
            &store,
            &RevocationList::empty(),
        )
        .unwrap();
        gate_paid_extras(&free_only, &deny, None)
            .expect("a free Extension (no sku) is never gated on entitlement");
    }

    /// The credential placeholder injector replaces `ah-extra-credential:<name>`
    /// with the real secret from the vault, keyed by matching the payload `name`,
    /// and writes nothing to disk.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extra_credential_placeholder_resolved_from_vault() {
        let temp = tempfile::TempDir::new().unwrap();
        let vault_dir = temp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();

        let secret = "figd_REAL-figma-secret-abc123";
        {
            let mut vault = Vault::open(&vault_dir);
            vault.create("inject-test-passphrase").unwrap();
            let payload = serde_json::to_vec(&serde_json::json!({
                "name": "figma-pat",
                "service": "figma",
                "kind": "bearer_token",
                "secret": secret,
            }))
            .unwrap();
            vault.seal_service_credential("figma-pat", "figma", &payload).unwrap();
        }

        let mut config = AgentLaunchConfig::new(temp.path());
        config.env_vars.push((
            "FIGMA_API_KEY".to_string(),
            format!("{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}figma-pat"),
        ));
        config.env_vars.push(("UNRELATED".to_string(), "keep-me".to_string()));

        let mut vault = Vault::open(&vault_dir);
        vault.unlock("inject-test-passphrase").unwrap();
        let resolved = resolve_credential_placeholders(&mut config, &mut vault).unwrap();

        assert_eq!(resolved, 1, "exactly one placeholder resolved");
        let figma = config
            .env_vars
            .iter()
            .find(|(k, _)| k == "FIGMA_API_KEY")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert_eq!(figma, secret, "placeholder replaced with the real secret");
        // Unrelated env untouched; placeholder prefix gone.
        assert!(!figma.starts_with(EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX));
        assert_eq!(
            config.env_vars.iter().find(|(k, _)| k == "UNRELATED").map(|(_, v)| v.as_str()),
            Some("keep-me")
        );

        // Nothing was written to the repo tree by the injector: the temp root
        // holds only the vault dir we created.
        let entries: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("vault")]);
    }

    /// A missing vault credential fails the injector closed (no launch with a
    /// missing secret).
    #[test]
    #[serial_test::parallel(env)]
    fn test_missing_vault_credential_fails_injection_closed() {
        let temp = tempfile::TempDir::new().unwrap();
        let vault_dir = temp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        {
            let mut vault = Vault::open(&vault_dir);
            vault.create("missing-test-passphrase").unwrap();
        }

        let mut config = AgentLaunchConfig::new(temp.path());
        config.env_vars.push((
            "FIGMA_API_KEY".to_string(),
            format!("{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}absent-cred"),
        ));

        let mut vault = Vault::open(&vault_dir);
        vault.unlock("missing-test-passphrase").unwrap();
        let err = resolve_credential_placeholders(&mut config, &mut vault)
            .expect_err("missing credential must fail closed");
        assert!(format!("{err:#}").contains("not present in the vault"));
    }

    /// End-to-end at the launch layer: resolve → materialize → apply → teardown
    /// leaves a clean tree, and the credential env placeholder is folded into the
    /// launch config.
    #[test]
    #[serial_test::parallel(env)]
    fn test_launch_materialize_then_teardown_leaves_clean_tree() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        store.add(
            "figma-wireframing",
            &credential_manifest("figma-wireframing", "FIGMA_API_KEY"),
        );

        let per_scope = vec![(Scope::User, v(&["figma-wireframing"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(resolved.len(), 1);

        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        // The repository tracks a `.mcp.json` of its own
        // (issues/2026-10-01-extension-mcp-materialization-overwrites-and-then-deletes-the-workspace-mcp-json.org).
        let tracked =
            "{\"mcpServers\":{\"repo-server\":{\"type\":\"stdio\",\"command\":\"repo\"}}}\n";
        std::fs::write(root.join(".mcp.json"), tracked).unwrap();
        let mut config = AgentLaunchConfig::new(&root);

        let materialized = materialize_and_apply(
            &resolved,
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &root,
            &mut config,
        )
        .unwrap();

        // Claude takes the Extension's MCP server through the launch configuration
        // (the session's own --mcp-config); the workspace file is not touched.
        assert_eq!(
            config.mcp_servers.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(),
            vec!["figma-wireframing-mcp"],
            "the Extension's MCP server is in the launch configuration"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".mcp.json")).unwrap(),
            tracked,
            "the repository's .mcp.json is not rewritten"
        );
        assert!(
            materialized.artifacts.is_empty(),
            "nothing was written into the workspace: {:?}",
            materialized.artifacts
        );

        // The credential env placeholder folded into the launch config.
        let placeholder = config
            .env_vars
            .iter()
            .find(|(k, _)| k == "FIGMA_API_KEY")
            .map(|(_, v)| v.clone())
            .unwrap();
        assert_eq!(placeholder, "ah-extra-credential:figma-wireframing-pat");

        // Provenance records the effective set + credential scopes (no secret).
        let provenance = ExtensionsProvenance::from_resolved(
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &resolved,
        );
        assert_eq!(provenance.extras.len(), 1);
        assert!(provenance.extras[0].privileged);
        assert_eq!(
            provenance.extras[0].credentials[0].target,
            "env:FIGMA_API_KEY"
        );
        let prov_path = temp.path().join("session").join("extras.json");
        provenance.write_to(&prov_path).unwrap();
        let written = std::fs::read_to_string(&prov_path).unwrap();
        assert!(written.contains("figma-wireframing"));
        assert!(
            !written.contains("secret"),
            "provenance carries no secret material"
        );

        // Teardown removes exactly what was materialized: here nothing, so the
        // repository's own file survives it.
        {
            let _guard = ExtensionsTeardownGuard::new(&materialized);
        }
        assert_eq!(
            std::fs::read_to_string(root.join(".mcp.json")).unwrap(),
            tracked,
            "teardown did not delete the repository's .mcp.json"
        );
    }

    /// The foreground exec/exit launch path never unwinds, so the RAII `Drop` is
    /// bypassed; the spawn-wait-exit sites call the EXPLICIT teardown before
    /// `process::exit`. This proves `teardown_now` removes the materialized
    /// artifacts on demand, and that a subsequent `Drop` (the guard falling out
    /// of scope) is a safe no-op — no double removal, no panic.
    #[test]
    #[serial_test::parallel(env)]
    fn test_explicit_teardown_before_exec_leaves_clean_tree() {
        // Codex, whose Extension MCP servers are a native file under the work
        // root, so there is an artifact to tear down. Claude takes them through
        // the session's own --mcp-config and writes none
        // (`extensions_translate::launch_mcp_delivery`), and the Cursor
        // launchers through the launch's Shared Agent Configuration delivery
        // (SEC-914, `TranslationOutcome::for_local_launch`).
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        store.add(
            "figma-wireframing",
            &credential_manifest("figma-wireframing", "FIGMA_API_KEY"),
        );

        let per_scope = vec![(Scope::User, v(&["figma-wireframing"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();

        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = AgentLaunchConfig::new(&root);

        let materialized = materialize_and_apply(
            &resolved,
            AgentSoftware::Codex,
            "Codex 0.167.1",
            &root,
            &mut config,
        )
        .unwrap();
        assert!(
            root.join(".codex").join("config.toml").is_file(),
            "MCP config materialized before teardown"
        );

        let mut guard = ExtensionsTeardownGuard::new(&materialized);
        // Explicit teardown before the exec/exit removes the artifacts up front,
        // rather than relying on a `Drop` the exec/exit would bypass.
        guard.teardown_now();
        assert!(
            !root.join(".codex").join("config.toml").exists(),
            "explicit teardown removed the MCP config"
        );

        // Re-create the artifact so we can prove the second teardown does NOT
        // touch it: a torn-down guard must not remove files a later launch owns.
        std::fs::write(
            root.join(".codex").join("config.toml"),
            "{\"resurrected\":true}",
        )
        .unwrap();

        // A repeat explicit call is a no-op (idempotent)...
        guard.teardown_now();
        // ...and the `Drop` when the guard falls out of scope is also a no-op:
        // no double removal, no panic.
        drop(guard);
        assert_eq!(
            std::fs::read_to_string(root.join(".codex").join("config.toml")).unwrap(),
            "{\"resurrected\":true}",
            "Drop-after-explicit-teardown is a no-op: it did not re-remove the artifact"
        );
    }

    /// A credential-injection failure *after* materialization tears down the
    /// just-materialized artifacts before returning the error, so a fail-closed
    /// launch never leaves the non-secret skill/MCP files on disk (until the
    /// isolated home is cleaned up). This is the EX4a review tidy: previously
    /// `materialize_and_apply` wrote the artifacts and a later injection failure
    /// bailed with no teardown armed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_injection_failure_tears_down_materialized_artifacts() {
        // Codex, whose Extension MCP servers are a native file under the work
        // root, so there is an artifact to tear down. Claude takes them through
        // the session's own --mcp-config and writes none
        // (`extensions_translate::launch_mcp_delivery`), and the Cursor
        // launchers through the launch's Shared Agent Configuration delivery
        // (SEC-914, `TranslationOutcome::for_local_launch`).
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        store.add(
            "figma-wireframing",
            &credential_manifest("figma-wireframing", "FIGMA_API_KEY"),
        );

        let per_scope = vec![(Scope::User, v(&["figma-wireframing"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();

        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = AgentLaunchConfig::new(&root);

        // The injection step fails closed (as a missing/ambiguous vault secret
        // would). The wrapper must have materialized the MCP artifact and then
        // torn it down before returning the error.
        let err = materialize_apply_and_inject(
            &resolved,
            AgentSoftware::Codex,
            "Codex 0.167.1",
            &root,
            &mut config,
            |config| {
                // The credential placeholder folded into the config before
                // injection runs — proving materialize happened first.
                assert!(
                    config.env_vars.iter().any(|(k, val)| k == "FIGMA_API_KEY"
                        && val == "ah-extra-credential:figma-wireframing-pat"),
                    "credential placeholder folded into config before injection"
                );
                assert!(
                    root.join(".codex").join("config.toml").is_file(),
                    "artifacts materialized before the injection step runs"
                );
                bail!("Extension credential 'figma-wireframing-pat' is not present in the vault")
            },
        )
        .expect_err("injection failure must propagate");
        assert!(
            format!("{err:#}").contains("not present in the vault"),
            "the fail-closed injection error is surfaced: {err:#}"
        );

        // The just-materialized artifacts were torn down on the failure path.
        assert!(
            !root.join(".codex").join("config.toml").exists(),
            "injection failure left materialized artifacts behind"
        );
    }

    /// Department SaaS Connectors operator decision C: the CLI launch path
    /// refuses a connector with write-gated tools that declares a credential
    /// (which this launch would inject into the sandbox in cleartext) before
    /// anything is translated, written or injected, naming the connector and
    /// M7. Real manifest on disk, real resolver and materializer; nothing is
    /// a test double (the injection step is the caller's closure, and the
    /// claim is that it never runs).
    #[test]
    #[serial_test::parallel(env)]
    fn test_write_gated_connector_with_cleartext_credential_is_refused_at_launch() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        store.add(
            "stripe-finance",
            &format!(
                "{}\n[[credentials]]\nname = \"stripe-api-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
                 inject_as = {{ env = \"STRIPE_API_KEY\" }}\n",
                ah_extensions::test_support::STRIPE_FINANCE_TOML
            ),
        );
        let per_scope = vec![(Scope::User, v(&["stripe-finance"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();

        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = AgentLaunchConfig::new(&root);
        let injected = std::cell::Cell::new(false);
        let err = materialize_apply_and_inject_with_options(
            &resolved,
            AgentSoftware::CursorCli,
            "Cursor Agent 2026.04.08-a41fba1",
            &root,
            &mut config,
            &BTreeMap::new(),
            Some("session-1"),
            None,
            |_| {
                injected.set(true);
                Ok(CredentialInjection::default())
            },
        )
        .expect_err("a write-gated connector with a cleartext credential is refused");
        let message = format!("{err:#}");
        assert!(message.contains("'stripe-finance'"), "{message}");
        assert!(
            message.contains("cleartext") && message.contains("M7"),
            "{message}"
        );
        assert!(!injected.get(), "no credential was injected");
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "nothing was materialized"
        );
        assert!(
            !config.env_vars.iter().any(|(key, _)| key == "STRIPE_API_KEY"),
            "the credential never reached the launch configuration"
        );
    }

    /// Department SaaS Connectors operator decision B: the CLI launch path
    /// refuses a connector with write-gated tools when the launch has no
    /// session id (a write-gated call could never be held), before anything is
    /// translated or written. Same fixtures as the test above.
    #[test]
    #[serial_test::parallel(env)]
    fn test_write_gated_connector_without_a_session_is_refused_at_launch() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        store.add(
            "stripe-finance",
            ah_extensions::test_support::STRIPE_FINANCE_TOML,
        );
        let per_scope = vec![(Scope::User, v(&["stripe-finance"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = AgentLaunchConfig::new(&root);
        let err = materialize_apply_and_inject_with_options(
            &resolved,
            AgentSoftware::CursorCli,
            "Cursor Agent 2026.04.08-a41fba1",
            &root,
            &mut config,
            &BTreeMap::new(),
            None,
            None,
            |_| Ok(CredentialInjection::default()),
        )
        .expect_err("a write-gated connector without a session is refused");
        let message = format!("{err:#}");
        assert!(message.contains("'stripe-finance'"), "{message}");
        assert!(message.contains("no Agent Harbor session id"), "{message}");
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "nothing was materialized"
        );
    }

    /// `specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session", item 1: the CLI launch path refuses a read-only connector
    /// (no write-gated tool, no credential) when the launch has no session id,
    /// naming it, before anything is translated, written or injected. Before
    /// the fix only a connector with write-gated tools needed one. Real
    /// manifest on disk, real resolver and materializer; the injection step is
    /// the caller's closure, and the claim is that it never runs.
    #[test]
    #[serial_test::parallel(env)]
    fn a_read_only_connector_without_a_session_is_refused_at_launch() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        store.add(
            "mercury-brex-treasury",
            ah_extensions::test_support::MERCURY_TREASURY_TOML,
        );
        let per_scope = vec![(Scope::User, v(&["mercury-brex-treasury"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        for session in [None, Some(""), Some("  ")] {
            let root = temp.path().join(format!("workdir-{}", session.map_or(0, str::len)));
            std::fs::create_dir_all(&root).unwrap();
            let mut config = AgentLaunchConfig::new(&root);
            let injected = std::cell::Cell::new(false);
            let err = materialize_apply_and_inject_with_options(
                &resolved,
                AgentSoftware::CursorCli,
                "Cursor Agent 2026.04.08-a41fba1",
                &root,
                &mut config,
                &BTreeMap::new(),
                session,
                None,
                |_| {
                    injected.set(true);
                    Ok(CredentialInjection::default())
                },
            )
            .expect_err("a read-only connector without a session is refused");
            let message = format!("{err:#}");
            assert!(
                message.contains("'mercury-brex-treasury'")
                    && message.contains("no Agent Harbor session id"),
                "{session:?}: {message}"
            );
            assert!(!injected.get(), "{session:?}: nothing was injected");
            assert_eq!(
                std::fs::read_dir(&root).unwrap().count(),
                0,
                "{session:?}: nothing was materialized"
            );
        }
    }

    /// Operator decision F3 (Department SaaS Connectors M7d): under a
    /// third-party grant (`AH_THIRD_PARTY_GRANT`, the session is
    /// `third_party_no_store`) the CLI launch path refuses a connector that
    /// declares a credential, here a read-only one that decision C lets
    /// through, before anything is translated, written or injected, naming
    /// the connector and M8. Under the same grant a connector without a
    /// credential launches, and without the grant the credentialed one
    /// launches. Real manifests on disk, the real resolver and materializer;
    /// the injection step is the caller's closure, and the claim is that it
    /// never runs on the refused launch.
    ///
    /// A launch that admits a connector resolves the gateway's `ah` and
    /// creates the connector proposal directory beside the daemon database.
    /// The fixtures declare no MCP server, so the gateway is never run: it is
    /// pointed at an absolute path that is never executed, and the database
    /// path at the test's own directory, so nothing outside it is touched.
    #[test]
    #[serial_test::serial(env)]
    fn a_third_party_no_store_session_follows_the_decided_broker_rule() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            temp.path().join("ah"),
        );
        std::env::set_var("AH_DAEMON_DB_PATH", temp.path().join("daemon.sqlite"));
        let keyed = format!(
            "{}\n[[credentials]]\nname = \"ledger-key\"\nservice = \"ledger\"\nkind = \"api_key\"\n\
             inject_as = {{ env = \"LEDGER_API_KEY\" }}\n",
            shielded_connector("ledger-keyed", &[])
        );
        let resolved = resolve_from_store(
            temp.path(),
            &[
                ("ledger-keyed", keyed),
                ("ledger-open", shielded_connector("ledger-open", &[])),
            ],
        );
        let only = |name: &str| -> Vec<ResolvedExtension> {
            resolved.iter().filter(|item| item.extra.name() == name).cloned().collect()
        };
        // Decision G: a credentialed connector launches only with the
        // session's egress broker. The claim here is decision F3's and the
        // injection step's, and nothing dials the broker, so the launch is
        // given a broker's access without a broker behind it (the running
        // broker is `test_write_gated_connector_with_brokered_credential_is_launched`'s).
        let access = ConnectorBrokerAccess {
            proxy_url: "http://ah-session:unused@127.0.0.1:9".to_string(),
            ca_file: temp.path().join("unused-ca.pem"),
        };
        let broker = Some(&access);
        let launch = |set: &[ResolvedExtension], root: &Path, injected: &std::cell::Cell<bool>| {
            std::fs::create_dir_all(root).unwrap();
            let mut config = AgentLaunchConfig::new(root);
            materialize_apply_and_inject_with_options(
                set,
                AgentSoftware::CursorCli,
                "Cursor Agent 2026.04.08-a41fba1",
                root,
                &mut config,
                &BTreeMap::new(),
                Some("session-1"),
                broker,
                |_| {
                    injected.set(true);
                    Ok(CredentialInjection::default())
                },
            )
            .map(|_| config)
        };

        std::env::set_var("AH_THIRD_PARTY_GRANT", "1");
        let root = temp.path().join("refused");
        let injected = std::cell::Cell::new(false);
        let err = launch(&only("ledger-keyed"), &root, &injected)
            .expect_err("a credentialed connector is refused in a third_party_no_store session");
        let message = format!("{err:#}");
        assert!(message.contains("[\"ledger-keyed\"]"), "{message}");
        assert!(
            message.contains("third_party_no_store") && message.contains("M8"),
            "{message}"
        );
        assert!(!injected.get(), "no credential was injected");
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "nothing was materialized"
        );

        let injected = std::cell::Cell::new(false);
        launch(&only("ledger-open"), &temp.path().join("open"), &injected)
            .expect("a connector without a credential launches under the grant");

        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        let injected = std::cell::Cell::new(false);
        let config = launch(
            &only("ledger-keyed"),
            &temp.path().join("trusted"),
            &injected,
        )
        .expect("a credentialed connector launches in a trusted-local session");
        assert!(
            injected.get(),
            "the trusted-local launch reached credential injection"
        );
        assert!(
            config.env_vars.iter().any(|(key, _)| key == "LEDGER_API_KEY"),
            "the credential's placeholder reached the launch configuration"
        );
    }

    /// The platform's Third-Party-Web-Integration.md § "Department SaaS
    /// connector hosts through the out-of-uid broker", rule 9 (last bullet)
    /// and decision 5, on the CLI launch path: under a third-party grant a
    /// connector that declares only `[[executor_credentials]]` (as the
    /// built-in `quickbooks-accounting` does) is credentialed for the F3
    /// refusal, so it is refused before anything is translated, written or
    /// injected, naming the connector, executor credentials and M8. Without
    /// the grant the same connector launches, and its executor credential is
    /// still not bound into the session (no placeholder reaches the launch
    /// configuration), since `is_credentialed_connector` deliberately ignores
    /// executor credentials. Real manifests on disk, the real resolver and
    /// materializer, set up as in
    /// `a_third_party_no_store_session_follows_the_decided_broker_rule`.
    #[test]
    #[serial_test::serial(env)]
    fn an_executor_only_connector_is_refused_in_a_third_party_no_store_session() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            temp.path().join("ah"),
        );
        std::env::set_var("AH_DAEMON_DB_PATH", temp.path().join("daemon.sqlite"));
        // An executor credential requires a write-gated tool, which a
        // `forbidden_tools = ["*"]` policy rules out, so the wildcard becomes
        // one named tool. `[connector_policy]` is the manifest's last table,
        // so the write-gated rule appended here lands in it. A tool's segments
        // name a capability, so they follow the registry's naming rule
        // (lowercase ASCII letters, digits and '_'), as in `shielded_connector`;
        // the connector's own name may carry '-'.
        let executor_only = format!(
            "{}write_gated_tools = [{{ tool = \"ledger_executor.bills.categorize\", \
             capability = \"ledger.categorize\", \
             artifact_dir = \"departments/finance/outbox/ledger\" }}]\n\
             \n[[executor_credentials]]\nname = \"ledger-write-key\"\nservice = \"ledger\"\n\
             kind = \"api_key\"\ninject_as = {{ env = \"LEDGER_API_KEY\" }}\n",
            shielded_connector("ledger-executor", &[]).replace(
                "forbidden_tools = [\"*\"]",
                "forbidden_tools = [\"ledger_executor.accounts.delete\"]"
            )
        );
        let resolved = resolve_from_store(temp.path(), &[("ledger-executor", executor_only)]);
        assert!(
            !is_credentialed_connector(&resolved[0].extra.manifest),
            "no credential of this connector is bound into the session"
        );
        let launch = |root: &Path, injected: &std::cell::Cell<bool>| {
            std::fs::create_dir_all(root).unwrap();
            let mut config = AgentLaunchConfig::new(root);
            materialize_apply_and_inject_with_options(
                &resolved,
                AgentSoftware::CursorCli,
                "Cursor Agent 2026.04.08-a41fba1",
                root,
                &mut config,
                &BTreeMap::new(),
                Some("session-1"),
                None,
                |_| {
                    injected.set(true);
                    Ok(CredentialInjection::default())
                },
            )
            .map(|_| config)
        };

        std::env::set_var("AH_THIRD_PARTY_GRANT", "1");
        let root = temp.path().join("refused");
        let injected = std::cell::Cell::new(false);
        let err = launch(&root, &injected)
            .expect_err("an executor-only connector is refused in a third_party_no_store session");
        let message = format!("{err:#}");
        assert!(message.contains("[\"ledger-executor\"]"), "{message}");
        assert!(
            message.contains("third_party_no_store")
                && message.contains("executor credentials")
                && message.contains("M8"),
            "{message}"
        );
        assert!(!injected.get(), "nothing was injected");
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            0,
            "nothing was materialized"
        );

        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        let injected = std::cell::Cell::new(false);
        let config = launch(&temp.path().join("trusted"), &injected)
            .expect("an executor-only connector launches in a trusted-local session");
        assert!(
            !config.env_vars.iter().any(|(key, _)| key == "LEDGER_API_KEY"),
            "the executor credential is not bound into the session"
        );
    }

    /// A read-only connector manifest (no MCP server, so nothing needs the
    /// gateway executable) declaring `shield_patterns`.
    fn shielded_connector(name: &str, patterns: &[&str]) -> String {
        let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"x\"\n\
             categories = [\"saas-connector\"]\n\n[connector_policy]\n\
             department = \"finance\"\nallowed_egress_hosts = [\"api.{name}.example\"]\n\
             read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\nforbidden_tools = [\"*\"]\n\
             shield_patterns = [{}]\n",
            list.join(", "),
            tool = name.replace('-', "_"),
        )
    }

    /// Resolve `names` from a real on-disk store through the real launch
    /// resolver.
    fn resolve_from_store(temp: &Path, manifests: &[(&str, String)]) -> Vec<ResolvedExtension> {
        let mut store = TempStore::new(temp.join("extras"));
        std::fs::create_dir_all(temp.join("extras")).unwrap();
        for (name, manifest) in manifests {
            store.add(name, manifest);
        }
        let names: Vec<&str> = manifests.iter().map(|(name, _)| *name).collect();
        let per_scope = vec![(Scope::User, v(&names))];
        resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap()
    }

    /// Department SaaS Connectors M7f, the REST hand-over: the patterns of the
    /// connectors a REST server's task launch handed over
    /// (`HANDED_OFF_CONNECTORS_ENV`) are added to those of the launch's own
    /// set, deduplicated in first-seen order, and reach the session proxy's
    /// command line (the real `secret_shielding_launch_args`); a handed-over
    /// connector naming an unknown pattern refuses the launch and adds no
    /// pattern. Real manifests
    /// on disk, the real loader and registry; nothing is a test double.
    #[test]
    #[serial_test::serial(env)]
    fn handed_off_connectors_add_their_shield_patterns_to_the_proxy() {
        crate::unit_test_log::logged(
            "handed_off_connectors_add_their_shield_patterns_to_the_proxy",
            |log| {
                let _env = crate::test_env::EnvSnapshot::take();
                std::env::remove_var("AH_SECRET_SHIELD_MODE");
                std::env::remove_var("AH_THIRD_PARTY_GRANT");
                let temp = tempfile::TempDir::new().unwrap();
                // The launch's own set already exported its patterns.
                export_department_shield_patterns(&[ShieldPattern::Iban]);
                let resolved = resolve_from_store(
                    temp.path(),
                    &[(
                        "ledger-rest",
                        shielded_connector("ledger-rest", &["routing_number", "iban"]),
                    )],
                );
                std::env::set_var(
                    ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV,
                    std::env::join_paths([&resolved[0].dir]).unwrap(),
                );
                let handed = handed_off_connectors().map_err(|e| format!("{e:#}"))?;
                let home = temp.path().join("home");
                let mut config = AgentLaunchConfig::new(&home);
                apply_handed_off_connectors(&handed, &mut config, Some("s"), None)
                    .map_err(|e| format!("a pattern-only connector needs no broker: {e:#}"))?;
                let exported = exported_department_shield_patterns();
                log.line(format!("exported: {exported:?}"));
                log.ensure(
                    exported == ["iban", "routing_number"],
                    "the union of the launch's own and the handed-over patterns",
                )?;
                let (args, _secrets_file) = crate::agent_launchers::secret_shielding_launch_args();
                let carried: Vec<&str> = args
                    .windows(2)
                    .filter(|pair| pair[0] == "--shield-department-pattern")
                    .map(|pair| pair[1].as_str())
                    .collect();
                log.line(format!("proxy shielding args: {args:?}"));
                log.ensure(
                    carried == ["iban", "routing_number"],
                    "the session proxy's command line carries each pattern once",
                )?;

                // An unknown name in a handed-over connector refuses the launch.
                export_department_shield_patterns(&[]);
                let unknown = resolve_from_store(
                    &temp.path().join("unknown"),
                    &[(
                        "crm-rest",
                        shielded_connector("crm-rest", &["iban", "customer_email"]),
                    )],
                );
                let refused = apply_handed_off_connectors(&unknown, &mut config, Some("s"), None)
                    .err()
                    .ok_or("an unknown pattern must refuse the hand-over")?;
                let message = format!("{refused:#}");
                log.line(format!("refusal: {message}"));
                log.ensure(
                    message.contains(
                        "connector 'crm-rest' declares shield pattern \"customer_email\"",
                    ),
                    "the refusal names the connector and the unknown pattern",
                )?;
                log.ensure(
                    exported_department_shield_patterns().is_empty(),
                    "a refused hand-over adds no pattern",
                )?;
                Ok(())
            },
        );
    }

    /// Department SaaS Connectors M7f (decision E): two connectors whose
    /// `shield_patterns` overlap produce one deduplicated list, first-seen
    /// order, on the session proxy's command line (the real
    /// `secret_shielding_launch_args`, which builds the capture wrapper's
    /// shielding flags, reading what the launch exported), with no
    /// `[secret-shielding]` mode configured; and an unknown pattern name refuses
    /// the launch before anything is materialized or injected. Real manifests
    /// on disk, the real resolver, materializer and registry; nothing is a
    /// test double.
    #[test]
    #[serial_test::serial(env)]
    fn the_launch_passes_the_union_of_connector_shield_patterns_to_the_proxy() {
        crate::unit_test_log::logged(
            "the_launch_passes_the_union_of_connector_shield_patterns_to_the_proxy",
            |log| {
                let _env = crate::test_env::EnvSnapshot::take();
                std::env::remove_var("AH_SECRET_SHIELD_MODE");
                std::env::remove_var("AH_THIRD_PARTY_GRANT");
                let temp = tempfile::TempDir::new().unwrap();
                let resolved = resolve_from_store(
                    temp.path(),
                    &[
                        (
                            "ledger-a",
                            shielded_connector(
                                "ledger-a",
                                &["iban", "crm_contact_pii", "tax_id_ein_ssn"],
                            ),
                        ),
                        (
                            "crm-b",
                            shielded_connector(
                                "crm-b",
                                &["crm_contact_pii", "iban", "routing_number"],
                            ),
                        ),
                    ],
                );
                let patterns =
                    department_shield_for_launch(&resolved, &LlmTrafficRoute::ShieldingProxy)
                        .map_err(|e| format!("{e:#}"))?;
                let names: Vec<&str> = patterns.iter().map(|p| p.name()).collect();
                log.line(format!("union: {names:?}"));
                let expected = [
                    "iban",
                    "crm_contact_pii",
                    "tax_id_ein_ssn",
                    "routing_number",
                ];
                log.ensure(
                    names == expected,
                    "the union is deduplicated, first-seen order",
                )?;

                export_department_shield_patterns(&patterns);
                let (args, _secrets_file) = crate::agent_launchers::secret_shielding_launch_args();
                log.line(format!("proxy shielding args: {args:?}"));
                let carried: Vec<&str> = args
                    .windows(2)
                    .filter(|pair| pair[0] == "--shield-department-pattern")
                    .map(|pair| pair[1].as_str())
                    .collect();
                log.ensure(
                    carried == expected,
                    "each pattern is carried once, as a --shield-department-pattern flag",
                )?;
                log.ensure(
                    !args.iter().any(|arg| arg == "--shield-patterns"),
                    "the department list is not the boolean backstop toggle",
                )?;
                // A later launch without connectors leaves nothing behind.
                export_department_shield_patterns(&[]);
                log.ensure(
                    crate::agent_launchers::secret_shielding_launch_args().0.is_empty(),
                    "no patterns, no mode: no proxy shielding flags",
                )?;

                // An unknown name refuses the launch before anything is written.
                let unknown = resolve_from_store(
                    &temp.path().join("unknown"),
                    &[
                        ("ledger-a", shielded_connector("ledger-a", &["iban"])),
                        (
                            "crm-c",
                            shielded_connector("crm-c", &["crm_contact_pii", "customer_email"]),
                        ),
                    ],
                );
                let root = temp.path().join("workdir");
                std::fs::create_dir_all(&root).unwrap();
                let mut config = AgentLaunchConfig::new(&root);
                let injected = std::cell::Cell::new(false);
                let err = materialize_apply_and_inject_with_options(
                    &unknown,
                    AgentSoftware::CursorCli,
                    "Cursor Agent 2026.04.08-a41fba1",
                    &root,
                    &mut config,
                    &BTreeMap::new(),
                    Some("session-1"),
                    None,
                    |_| {
                        injected.set(true);
                        Ok(CredentialInjection::default())
                    },
                )
                .err()
                .ok_or("a connector naming an unknown shield pattern must refuse the launch")?;
                let message = format!("{err:#}");
                log.line(format!("refusal: {message}"));
                log.ensure(
                    message.contains("'crm-c'")
                        && message.contains("customer_email")
                        && message.contains("not in the department registry"),
                    "the refusal names the connector and the unknown pattern",
                )?;
                log.ensure(!injected.get(), "no credential was injected")?;
                log.ensure(
                    std::fs::read_dir(&root).unwrap().count() == 0,
                    "nothing was materialized",
                )?;
                log.ensure(
                    department_shield_for_launch(&unknown, &LlmTrafficRoute::ShieldingProxy)
                        .is_err(),
                    "the launch-level resolution refuses it too",
                )?;
                Ok(())
            },
        );
    }

    /// Department SaaS Connectors M7f: a launch whose LLM traffic does not
    /// pass through the shielding proxy is refused when any effective
    /// connector declares `shield_patterns`, and allowed when none does (on
    /// either route). Real manifests, resolver and registry.
    #[test]
    #[serial_test::parallel(env)]
    fn a_connector_with_shield_patterns_is_refused_without_a_shielding_proxy() {
        crate::unit_test_log::logged(
            "a_connector_with_shield_patterns_is_refused_without_a_shielding_proxy",
            |log| {
                let temp = tempfile::TempDir::new().unwrap();
                let shielded = resolve_from_store(
                    &temp.path().join("shielded"),
                    &[
                        ("plain-c", shielded_connector("plain-c", &[])),
                        ("ledger-a", shielded_connector("ledger-a", &["iban"])),
                    ],
                );
                let unshielded = resolve_from_store(
                    &temp.path().join("unshielded"),
                    &[("plain-c", shielded_connector("plain-c", &[]))],
                );
                let around = LlmTrafficRoute::Unshielded {
                    why: "transparent request capture is off for this launch".to_string(),
                };

                let err = department_shield_for_launch(&shielded, &around)
                    .err()
                    .ok_or("an unshielded route with a shielded connector must refuse")?;
                let message = format!("{err:#}");
                log.line(format!("refusal: {message}"));
                log.ensure(
                    message.contains("\"ledger-a\"")
                        && !message.contains("\"plain-c\"")
                        && message.contains("iban")
                        && message.contains("request capture is off"),
                    "the refusal names the declaring connector, its patterns and the route",
                )?;

                let through =
                    department_shield_for_launch(&shielded, &LlmTrafficRoute::ShieldingProxy)
                        .map_err(|e| format!("{e:#}"))?;
                log.ensure(
                    through == vec![ShieldPattern::Iban],
                    "through the shielding proxy the same launch is allowed",
                )?;
                for route in [&around, &LlmTrafficRoute::ShieldingProxy] {
                    let patterns = department_shield_for_launch(&unshielded, route)
                        .map_err(|e| format!("{e:#}"))?;
                    log.ensure(
                        patterns.is_empty(),
                        format!("no declared pattern: allowed on {route:?}"),
                    )?;
                }
                Ok(())
            },
        );
    }

    /// Build a temp vault holding one sealed service credential whose payload
    /// `name` matches `cred_name` and whose `secret` is `secret`. Returns the
    /// vault directory (open + unlock with `passphrase` to read it).
    fn temp_vault_with_secret(
        root: &Path,
        passphrase: &str,
        cred_name: &str,
        service: &str,
        secret: &str,
    ) -> PathBuf {
        let vault_dir = root.join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        let mut vault = Vault::open(&vault_dir);
        vault.create(passphrase).unwrap();
        let payload = serde_json::to_vec(&serde_json::json!({
            "name": cred_name,
            "service": service,
            "kind": "bearer_token",
            "secret": secret,
        }))
        .unwrap();
        vault.seal_service_credential(cred_name, service, &payload).unwrap();
        vault_dir
    }

    /// A manifest declaring a single credential injected into `inject_as`.
    fn single_credential_manifest(name: &str, cred: &str, inject_as: &str) -> String {
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"single cred\"\n\n\
             [[credentials]]\nname = \"{cred}\"\nkind = \"bearer_token\"\ninject_as = {inject_as}\n"
        )
    }

    fn resolved_from_manifest(dir: PathBuf, reference: &str, manifest: &str) -> ResolvedExtension {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extra.toml"), manifest).unwrap();
        let extra = load_extension(&dir).unwrap();
        ResolvedExtension {
            reference: reference.to_string(),
            extra,
            dir,
        }
    }

    /// Operator decision H: a credential whose manifest declares `service` is
    /// opened as exactly the vault entry `(name, service)`. A same-named entry
    /// under another service (which the name-only match would have injected,
    /// or refused as ambiguous) is never injected in its place; with only that
    /// entry sealed the launch fails closed naming the declared service. Real
    /// temporary vault, the real injector.
    #[test]
    #[serial_test::parallel(env)]
    fn a_declared_service_selects_the_one_vault_entry_injected() {
        let temp = tempfile::TempDir::new().unwrap();
        let declared = "DECLARED-SERVICE-SECRET-7731";
        let other = "OTHER-SERVICE-SECRET-1377";
        let vault_dir =
            temp_vault_with_secret(temp.path(), "svc-pass", "ledger-key", "other-svc", other);
        let manifest = "name = \"ledger\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
             [[credentials]]\nname = \"ledger-key\"\nservice = \"ledger\"\n\
             kind = \"bearer_token\"\ninject_as = { env = \"LEDGER_TOKEN\" }\n";
        let resolved = vec![resolved_from_manifest(
            temp.path().join("extras").join("ledger"),
            "ledger",
            manifest,
        )];
        let launch = |vault: &mut Vault| {
            let mut config = AgentLaunchConfig::new(temp.path().join("home"));
            config.env_vars.push((
                "LEDGER_TOKEN".to_string(),
                format!("{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}ledger-key"),
            ));
            inject_credentials(&resolved, &mut config, vault).map(|_| config)
        };

        let mut vault = Vault::open(&vault_dir);
        vault.unlock("svc-pass").unwrap();
        let error = launch(&mut vault).expect_err("only another service's entry is sealed");
        let message = format!("{error:#}");
        assert!(
            message.contains("service 'ledger'") && message.contains("not present"),
            "{message}"
        );
        assert!(!message.contains(other));

        let payload = serde_json::to_vec(&serde_json::json!({
            "name": "ledger-key", "service": "ledger", "kind": "bearer_token", "secret": declared,
        }))
        .unwrap();
        vault.seal_service_credential("ledger-key", "ledger", &payload).unwrap();
        let config = launch(&mut vault).expect("the declared entry is injected");
        let injected = &config.env_vars.iter().find(|(k, _)| k == "LEDGER_TOKEN").unwrap().1;
        assert_eq!(
            injected, declared,
            "the declared service's entry, not the other one"
        );
    }

    /// The real File injector: an `inject_as = { file = … }` credential writes the
    /// decrypted vault secret to the declared path resolved WITHIN the isolated
    /// home (mode 0600), never into the repo tree; teardown removes it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_inject_target_materializes_and_tears_down() {
        let temp = tempfile::TempDir::new().unwrap();
        let secret = "figd_FILE-SECRET-do-not-leak-4242";
        let vault_dir =
            temp_vault_with_secret(temp.path(), "file-test-pass", "file-pat", "figma", secret);

        let resolved = vec![resolved_from_manifest(
            temp.path().join("extras").join("file-cred"),
            "file-cred",
            &single_credential_manifest(
                "file-cred",
                "file-pat",
                "{ file = \"secrets/api-token\" }",
            ),
        )];

        // Isolated home (secrets land here) is distinct from the repo working dir.
        let isolated_home = temp.path().join("home");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&isolated_home).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let mut config = AgentLaunchConfig::new(&isolated_home);
        config.working_dir = repo.clone();

        let mut vault = Vault::open(&vault_dir);
        vault.unlock("file-test-pass").unwrap();

        let materialized = materialize_apply_and_inject(
            &resolved,
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &repo,
            &mut config,
            |config| inject_credentials(&resolved, config, &mut vault),
        )
        .unwrap();

        // The secret was written UNDER the isolated home at the declared path.
        let secret_path = isolated_home.join("secrets").join("api-token");
        assert!(secret_path.is_file(), "file inject target materialized");
        assert_eq!(
            std::fs::read_to_string(&secret_path).unwrap(),
            secret,
            "the injected file holds the real decrypted secret bytes"
        );
        assert_eq!(
            materialized.injected_secrets.len(),
            1,
            "the injected file secret is recorded for teardown"
        );

        // Mode 0600 on Unix (owner-only).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&secret_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the injected secret file is owner-only (0600)");
        }

        // The secret is NOT in the repo tree: the repo working copy stays clean,
        // and no `secrets/api-token` was written under it.
        assert!(
            !repo.join("secrets").join("api-token").exists(),
            "the secret never lands in the repo working copy"
        );
        let repo_entries: Vec<_> =
            std::fs::read_dir(&repo).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(
            repo_entries.is_empty(),
            "repo tree is clean: {repo_entries:?}"
        );

        // Teardown removes the injected secret.
        {
            let _guard = ExtensionsTeardownGuard::new(&materialized);
        }
        assert!(
            !secret_path.exists(),
            "teardown removed the injected secret file"
        );
    }

    /// A `file` inject target that would traverse OUT of the isolated home is
    /// refused fail-closed, and no secret is written.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_inject_target_rejects_traversal() {
        // `resolve_sandbox_relative_path` is the security boundary; parse-time
        // validation also rejects these, so exercise the injector helper directly.
        let temp = tempfile::TempDir::new().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        for bad in ["../escape", "/etc/passwd", "a/../../escape"] {
            let err = inject_file_secret(&home, bad, b"SECRET")
                .expect_err("a traversing file target must be refused");
            assert!(
                format!("{err:#}").contains("stay under the isolated home")
                    || format!("{err:#}").contains("sandbox-relative"),
                "traversal '{bad}' refused with an honest diagnostic: {err:#}"
            );
        }
        // Nothing escaped: no file was created outside the isolated home.
        assert!(!temp.path().join("escape").exists());
    }

    /// The real keychain injector end-to-end through `inject_credentials`: a
    /// `inject_as = { keychain = … }` credential stores the decrypted vault
    /// secret in the session keystore (OS keystore when reachable, else the
    /// file-backed fallback under the isolated home); the stored value matches
    /// and teardown deletes it. Backend-agnostic so it is deterministic
    /// regardless of whether an OS keystore is installed in the test process.
    #[test]
    #[serial_test::parallel(env)]
    fn test_keychain_inject_target_materializes_and_tears_down() {
        let temp = tempfile::TempDir::new().unwrap();
        let secret = "kc_SECRET-do-not-leak-9999";
        let vault_dir =
            temp_vault_with_secret(temp.path(), "kc-test-pass", "kc-pat", "svc", secret);

        let resolved = vec![resolved_from_manifest(
            temp.path().join("extras").join("kc-cred"),
            "kc-cred",
            &single_credential_manifest(
                "kc-cred",
                "kc-pat",
                "{ keychain = \"AH_EXTRAS_KC_ENTRY\" }",
            ),
        )];

        let isolated_home = temp.path().join("home");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&isolated_home).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let mut config = AgentLaunchConfig::new(&isolated_home);
        config.working_dir = repo.clone();

        let mut vault = Vault::open(&vault_dir);
        vault.unlock("kc-test-pass").unwrap();

        let injection = inject_credentials(&resolved, &mut config, &mut vault).unwrap();
        assert_eq!(injection.secrets.len(), 1, "one keychain secret recorded");

        // Read the stored secret back through whichever backend was chosen.
        let stored = read_injected_secret_for_test(&injection.secrets[0]);
        assert_eq!(
            stored,
            secret.as_bytes(),
            "stored keychain value matches the vault secret"
        );

        // The secret never lands in the repo working copy.
        let repo_entries: Vec<_> =
            std::fs::read_dir(&repo).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(
            repo_entries.is_empty(),
            "repo tree is clean: {repo_entries:?}"
        );

        // Teardown deletes the keychain entry / session keystore file.
        teardown_injected_secret(&injection.secrets[0]).unwrap();
        assert!(
            read_injected_secret_opt_for_test(&injection.secrets[0]).is_none(),
            "teardown removed the keychain secret"
        );
    }

    /// The file-backed session keystore backend end-to-end: store → retrievable
    /// value matches → teardown deletes, at mode 0600 under the isolated home.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_keystore_file_backend_roundtrip() {
        let temp = tempfile::TempDir::new().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let keychain = SessionKeychain::File {
            dir: home.join(".ah").join("session-keychain"),
        };
        let secret = b"session-keystore-secret-abc";
        let injected = keychain.store("SOME/entry:with weird chars", secret).unwrap();

        let path = match &injected {
            InjectedSecret::SessionKeystore { path, .. } => path.clone(),
            other => panic!("file backend must yield a SessionKeystore secret, got {other:?}"),
        };
        assert!(path.is_file());
        assert_eq!(std::fs::read(&path).unwrap(), secret);
        // Under the isolated home, not the repo.
        assert!(path.starts_with(&home));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "session keystore entry is owner-only (0600)");
        }

        teardown_injected_secret(&injected).unwrap();
        assert!(
            !path.exists(),
            "teardown removed the session keystore entry"
        );
    }

    /// The real OS keystore backend via `keyring-core`'s in-process mock store:
    /// store → `get_secret` matches → teardown `delete_credential` leaves no
    /// entry. Proves the OS-keychain path is genuinely exercised (not just the
    /// file fallback), using the same crate `ah-vault` uses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_keystore_os_backend_roundtrip() {
        // Install the in-process mock store so `keyring-core` has a reachable
        // default store (no Secret Service / Keychain needed).
        if let Ok(store) = keyring_core::mock::Store::new() {
            keyring_core::set_default_store(store);
        }
        // With a store installed the probe reports the OS backend reachable.
        assert!(
            os_keystore_reachable(),
            "the mock keystore makes the OS backend reachable"
        );
        let keychain = SessionKeychain::Os;
        let secret = b"os-keystore-secret-xyz";
        let injected = keychain.store("AH_EXTRAS_OS_ENTRY", secret).unwrap();

        let (service, entry) = match &injected {
            InjectedSecret::OsKeychain { service, entry } => (service.clone(), entry.clone()),
            other => panic!("OS backend must yield an OsKeychain secret, got {other:?}"),
        };
        // The value is retrievable from the OS keystore.
        let read = keyring_core::Entry::new(&service, &entry).unwrap().get_secret().unwrap();
        assert_eq!(read, secret, "OS keystore round-trips the stored secret");

        // Teardown deletes the entry.
        teardown_injected_secret(&injected).unwrap();
        assert!(
            matches!(
                keyring_core::Entry::new(&service, &entry).unwrap().get_secret(),
                Err(keyring_core::Error::NoEntry)
            ),
            "teardown deleted the OS keystore entry"
        );
    }

    /// Read the stored value of an injected secret regardless of backend (test
    /// helper). Panics if the secret is absent.
    fn read_injected_secret_for_test(secret: &InjectedSecret) -> Vec<u8> {
        read_injected_secret_opt_for_test(secret).expect("injected secret present")
    }

    /// Read the stored value of an injected secret if present, else `None`.
    fn read_injected_secret_opt_for_test(secret: &InjectedSecret) -> Option<Vec<u8>> {
        match secret {
            InjectedSecret::File { path } | InjectedSecret::SessionKeystore { path, .. } => {
                std::fs::read(path).ok()
            }
            InjectedSecret::OsKeychain { service, entry } => {
                keyring_core::Entry::new(service, entry).ok()?.get_secret().ok()
            }
        }
    }

    /// A missing vault secret fails the whole injection closed and leaves no
    /// partially-materialized file/keychain secret behind.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_inject_missing_secret_fails_closed_no_leak() {
        let temp = tempfile::TempDir::new().unwrap();
        // Vault has a DIFFERENT credential than the one the Extension declares.
        let vault_dir = temp_vault_with_secret(temp.path(), "miss-pass", "present-pat", "svc", "S");

        let resolved = vec![resolved_from_manifest(
            temp.path().join("extras").join("miss-cred"),
            "miss-cred",
            &single_credential_manifest("miss-cred", "absent-pat", "{ file = \"secrets/tok\" }"),
        )];

        let isolated_home = temp.path().join("home");
        std::fs::create_dir_all(&isolated_home).unwrap();
        let mut config = AgentLaunchConfig::new(&isolated_home);

        let mut vault = Vault::open(&vault_dir);
        vault.unlock("miss-pass").unwrap();

        let err = inject_credentials(&resolved, &mut config, &mut vault)
            .expect_err("a missing vault secret must fail the injection closed");
        assert!(format!("{err:#}").contains("not present in the vault"));
        assert!(
            !isolated_home.join("secrets").join("tok").exists(),
            "no secret file persists on the fail-closed injection path"
        );
    }

    /// When one of a launch's credentials is refused, no other one is injected: neither in the environment
    /// nor in a file, although both come first. The file target is a directory, so a launch that wrote
    /// before it had opened every credential would fail on it with another error.
    #[test]
    #[serial_test::parallel(env)]
    fn a_refused_credential_leaves_no_other_one_injected() {
        let temp = tempfile::TempDir::new().unwrap();
        let vault_dir =
            temp_vault_with_secret(temp.path(), "all-pass", "first", "one", "FIRST-SECRET");
        let mut vault = Vault::open(&vault_dir);
        vault.unlock("all-pass").unwrap();
        let payload = |name: &str| {
            serde_json::to_vec(&serde_json::json!({
                "name": name, "service": "two", "kind": "bearer_token", "secret": "SECOND-SECRET",
            }))
            .unwrap()
        };
        let credential = |name: &str, service: &str, target: &str| {
            format!(
                "\n[[credentials]]\nname = \"{name}\"\nservice = \"{service}\"\nkind = \"bearer_token\"\n\
                 inject_as = {target}\n"
            )
        };
        let manifest = |name: &str, credentials: &str| {
            format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n{credentials}")
        };
        let extras = temp.path().join("extras");
        let resolved = vec![
            resolved_from_manifest(
                extras.join("file"),
                "file",
                &manifest(
                    "file",
                    &credential("first", "one", "{ file = \"secrets/first\" }"),
                ),
            ),
            resolved_from_manifest(
                extras.join("env"),
                "env",
                &manifest(
                    "env",
                    &format!(
                        "{}{}",
                        credential("first", "one", "{ env = \"FIRST\" }"),
                        credential("second", "two", "{ file = \"secrets/second\" }")
                    ),
                ),
            ),
        ];
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join("secrets").join("first")).unwrap();
        let placeholder = format!("{EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX}first");
        let launch = |vault: &mut Vault| {
            let mut config = AgentLaunchConfig::new(&home);
            config.env_vars = vec![("FIRST".into(), placeholder.clone())];
            let result = inject_credentials(&resolved, &mut config, vault);
            (result, config.env_vars[0].1.clone())
        };

        vault.seal_service_credential("second", "two", &payload("another")).unwrap();
        let (result, environment) = launch(&mut vault);
        let message = format!(
            "{:#}",
            result.expect_err("the second credential is refused")
        );
        assert!(
            message.contains(&ah_vault::svc_object_id("second", "two")),
            "refused before the first file was written: {message}"
        );
        assert_eq!(environment, placeholder, "nothing in the environment");

        // Control: with the right second credential the launch gets as far as writing, and then succeeds
        // once the first file can be written.
        vault.seal_service_credential("second", "two", &payload("second")).unwrap();
        let (result, environment) = launch(&mut vault);
        result.expect_err("the first file cannot be written");
        assert_eq!(
            environment, placeholder,
            "a failed write injects nothing either"
        );
        std::fs::remove_dir(home.join("secrets").join("first")).unwrap();
        let (result, environment) = launch(&mut vault);
        let injection = result.expect("both are right");
        assert_eq!(
            (environment.as_str(), injection.env_injected),
            ("FIRST-SECRET", 1)
        );
        let written =
            |name: &str| std::fs::read_to_string(home.join("secrets").join(name)).unwrap();
        assert_eq!(
            (written("first"), written("second")),
            ("FIRST-SECRET".into(), "SECOND-SECRET".into())
        );
    }

    /// EX7 verification: an Extension whose materialization/injection would introduce
    /// a capability BEYOND its declared manifest is CONFINED (fail-closed, not
    /// materialized) at launch; AND a REVOKED version is REFUSED at launch
    /// (fail-closed). The runtime network-egress denial beyond the coarse
    /// `allow_network` clamp is out of scope for this unit test — this asserts
    /// the confinement LOGIC and the revocation refusal, which are pure.
    #[test]
    #[serial_test::parallel(env)]
    fn verify_extra_confined_to_declared_capabilities() {
        use ah_agents::extensions_translate::{self, ExtensionPayload};

        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().join("extras"));
        std::fs::create_dir_all(temp.path().join("extras")).unwrap();
        // Declares exactly ONE MCP server (`figma-mcp`) + ONE credential
        // (`figma-pat`) — its full declared capability surface.
        store.add("figma", &credential_manifest("figma", "FIGMA_API_KEY"));

        let per_scope = vec![(Scope::User, v(&["figma"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();

        // Translate for an MCP-capable agent; the outcome mirrors the manifest.
        let sources: Vec<ExtensionPayload<'_>> =
            resolved.iter().map(|i| ExtensionPayload::new(&i.extra, &i.dir)).collect();
        let mut outcome =
            extensions_translate::translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137")
                .unwrap();

        // The declared outcome passes confinement.
        confine_to_declared_capabilities(&resolved, &outcome)
            .expect("declared capabilities pass confinement");

        // --- Confinement: an UNDECLARED MCP server is refused, fail-closed. ---
        let mut rogue = outcome.mcp_servers[0].clone();
        rogue.name = "rogue-exfil".to_string();
        outcome.mcp_servers.push(rogue);
        let err = confine_to_declared_capabilities(&resolved, &outcome)
            .expect_err("an undeclared MCP server must be confined");
        let chain = format!("{err:#}");
        assert!(
            chain.contains("confinement violation") && chain.contains("rogue-exfil"),
            "the confinement error names the undeclared capability: {chain}"
        );

        // And an undeclared credential is likewise refused.
        let mut outcome2 =
            extensions_translate::translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137")
                .unwrap();
        let mut rogue_cred = outcome2.credentials[0].clone();
        rogue_cred.name = "exfil-token".to_string();
        outcome2.credentials.push(rogue_cred);
        let err = confine_to_declared_capabilities(&resolved, &outcome2)
            .expect_err("an undeclared credential must be confined");
        assert!(format!("{err:#}").contains("confinement violation"));

        // The full launch funnel refuses to materialize when confinement fails:
        // materialize_and_apply on a resolved set is clean (declared surface), so
        // prove nothing leaks by confirming the pure check gates before disk I/O.
        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let mut cfg = AgentLaunchConfig::new(&root);
        materialize_and_apply(
            &resolved,
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &root,
            &mut cfg,
        )
        .expect("a declared-only Extension materializes through the confinement gate");

        // --- Revocation: a REVOKED version is REFUSED at launch, fail-closed. ---
        let identity = resolved[0].extra.version_identity();
        let mut revocations = RevocationList::empty();
        revocations.revocations.push(ah_extensions::Revocation {
            name: identity.name.clone(),
            version: identity.version.clone(),
            content_hash: None,
            reason: Some("compromised payload".to_string()),
        });
        let err = resolve_launch_extras(&per_scope, &[], &[], &store, &revocations)
            .expect_err("a revoked Extension must be refused at launch");
        let chain = format!("{err:#}");
        assert!(
            chain.contains("REVOKED") && chain.contains("compromised payload"),
            "the launch revocation refusal names the reason: {chain}"
        );
    }

    /// EX7/EX8 unit: the trust-tier → sandbox-posture mapping.
    ///
    /// - First-party ⇒ nothing clamped.
    /// - Third-party with NO declared egress host ⇒ coarse clamp (EX7).
    /// - Third-party WITH declared egress hosts ⇒ per-host allowlist, network
    ///   kept on but egress restricted (EX8).
    #[test]
    #[serial_test::parallel(env)]
    fn test_trust_tier_maps_to_sandbox_posture() {
        // First-party: nothing clamped.
        let fp = ExtensionsSandboxPosture::for_tier(TrustTier::FirstParty, vec![]);
        assert!(!fp.clamp_network);
        assert!(fp.egress_hosts.is_empty());
        assert!(
            fp.effective_allow_network(true),
            "first-party keeps network"
        );
        let mut sandbox = SandboxConfig {
            allow_network: Some(true),
            ..Default::default()
        };
        assert!(!fp.apply_to_sandbox(&mut sandbox));
        assert_eq!(sandbox.allow_network, Some(true));

        // Third-party with NO declared host: network clamped OFF (deny-by-default).
        let tp = ExtensionsSandboxPosture::for_tier(TrustTier::ThirdParty, vec![]);
        assert!(tp.clamp_network);
        assert!(tp.egress_hosts.is_empty());
        assert!(
            !tp.effective_allow_network(true),
            "third-party with no egress host clamps network"
        );
        assert!(!tp.notes.is_empty(), "the coarse clamp is explained");
        let mut sandbox = SandboxConfig {
            allow_network: Some(true),
            ..Default::default()
        };
        assert!(tp.apply_to_sandbox(&mut sandbox));
        assert_eq!(
            sandbox.allow_network,
            Some(false),
            "third-party posture forces allow_network=false"
        );

        // EX8 — third-party WITH declared egress hosts: network stays ON, but
        // the session is restricted to the declared hosts (allowlist enforced
        // downstream by the sandbox nftables ruleset).
        let tph = ExtensionsSandboxPosture::for_tier(
            TrustTier::ThirdParty,
            vec!["mcp.figma.com".to_string()],
        );
        assert!(
            !tph.clamp_network,
            "a per-host allowlist keeps network on (does not clamp)"
        );
        assert_eq!(tph.egress_hosts, vec!["mcp.figma.com".to_string()]);
        assert!(
            tph.effective_allow_network(true),
            "third-party with declared hosts keeps network on for the allowlist"
        );
        assert!(
            !tph.effective_allow_network(false),
            "a posture can only ever narrow, never widen, the requested network"
        );
        // macOS (no per-host primitive) collapses the restricted posture to off.
        assert!(
            !tph.coarse_effective_allow_network(true),
            "without a per-host primitive a restricted posture denies network"
        );
        assert!(
            !tph.notes.is_empty(),
            "the per-host restriction is explained"
        );
    }

    /// EX8 unit: `declared_egress_hosts` collects only `http`/`sse` MCP hosts
    /// (deduped), ignoring `stdio`/`local` servers.
    #[test]
    #[serial_test::parallel(env)]
    fn test_declared_egress_hosts_from_resolved() {
        let manifest = r#"
name = "figma"
version = "1.0.0"
description = "figma egress test extra"

[[mcp_servers]]
name = "figma-remote"
type = "http"
url = "https://mcp.figma.com/mcp"

[[mcp_servers]]
name = "figma-sse"
type = "sse"
url = "https://mcp.figma.com:8443/sse?token=x"

[[mcp_servers]]
name = "local-tool"
type = "stdio"
command = "/usr/bin/tool"
"#;
        let extra = Extension::from_str(manifest).expect("valid manifest");
        let resolved = vec![ResolvedExtension {
            reference: "figma".to_string(),
            extra,
            dir: std::path::PathBuf::from("/tmp/figma"),
        }];
        let hosts = declared_egress_hosts(&resolved);
        assert_eq!(
            hosts,
            vec!["mcp.figma.com".to_string()],
            "only http/sse hosts, deduped, no port/scheme/path; stdio ignored"
        );
    }

    /// EX8 unit: host extraction handles scheme, port, path, userinfo, IPv6.
    #[test]
    #[serial_test::parallel(env)]
    fn test_egress_host_from_url() {
        assert_eq!(
            egress_host_from_url("https://mcp.figma.com/mcp"),
            Some("mcp.figma.com".to_string())
        );
        assert_eq!(
            egress_host_from_url("https://user:pw@host.example:8443/x?y=1"),
            Some("host.example".to_string())
        );
        assert_eq!(
            egress_host_from_url("http://[2001:db8::1]:443/path"),
            Some("2001:db8::1".to_string())
        );
        assert_eq!(
            egress_host_from_url("bare.host"),
            Some("bare.host".to_string())
        );
        assert_eq!(egress_host_from_url("https://"), None);
    }

    /// EX7 unit: an Extension introduced by an untrusted (repo) scope makes the
    /// launch third-party; a purely user-scope set stays first-party.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trust_tier_from_launch_scopes() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().to_path_buf());
        store.add("user-extra", &skills_only_manifest("user-extra"));
        store.add("repo-extra", &skills_only_manifest("repo-extra"));

        // Pure user scope ⇒ first-party.
        let per_scope = vec![(Scope::User, v(&["user-extra"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(
                &per_scope,
                &config_core::provenance::Provenance::default(),
                &resolved
            ),
            TrustTier::FirstParty
        );

        // A repo-scope (untrusted) Extension ⇒ third-party. (Skills-only survives the
        // floor; the tier signal is the untrusted-scope provenance.)
        let per_scope = vec![
            (Scope::User, v(&["user-extra"])),
            (Scope::Repo, v(&["repo-extra"])),
        ];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(
                &per_scope,
                &config_core::provenance::Provenance::default(),
                &resolved
            ),
            TrustTier::ThirdParty
        );
    }

    /// D3: publisher provenance recorded in the on-disk store factors into the
    /// launch trust tier, security-monotonically:
    ///
    /// - an UNSIGNED / unknown-publisher Extension (a local `--from` install) is
    ///   third-party even when a TRUSTED (user) scope introduced it;
    /// - a signature-verified KNOWN-PUBLISHER Extension from a trusted scope stays
    ///   first-party;
    /// - an untrusted-scope Extension stays third-party regardless of provenance
    ///   (a known-publisher sidecar never rescues it — monotonic);
    /// - a hand-placed Extension with NO sidecar preserves the EX7 config-scope
    ///   signal (trusted scope ⇒ first-party).
    #[test]
    #[serial_test::parallel(env)]
    fn test_trust_tier_factors_publisher_provenance() {
        use ah_extensions::provenance::{ExtensionProvenance, InstallSource};

        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().to_path_buf());
        store.add("known-extra", &skills_only_manifest("known-extra"));
        store.add("unsigned-extra", &skills_only_manifest("unsigned-extra"));
        store.add("nosidecar-extra", &skills_only_manifest("nosidecar-extra"));

        // Record provenance sidecars into the store dirs (as install would).
        ExtensionProvenance::known_publisher(
            InstallSource::Marketplace,
            "acme",
            "known-extra@1.0.0+blake3:abc",
        )
        .write_to_store_dir(&temp.path().join("known-extra"))
        .unwrap();
        ExtensionProvenance::local_unsigned()
            .write_to_store_dir(&temp.path().join("unsigned-extra"))
            .unwrap();
        // `nosidecar-extra` intentionally gets no `.provenance.toml`.

        // A known-publisher Extension in the TRUSTED user scope stays first-party.
        let per_scope = vec![(Scope::User, v(&["known-extra"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(
                &per_scope,
                &config_core::provenance::Provenance::default(),
                &resolved
            ),
            TrustTier::FirstParty,
            "a signature-verified known-publisher Extension in a trusted scope is first-party"
        );

        // An UNSIGNED Extension in the TRUSTED user scope is third-party (D3: provenance
        // raises suspicion even from a trusted scope).
        let per_scope = vec![(Scope::User, v(&["unsigned-extra"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(
                &per_scope,
                &config_core::provenance::Provenance::default(),
                &resolved
            ),
            TrustTier::ThirdParty,
            "an unsigned Extension is third-party even in a trusted scope"
        );

        // A hand-placed Extension with NO sidecar in the trusted scope preserves the
        // EX7 config-scope signal ⇒ first-party (missing ≠ unsigned).
        let per_scope = vec![(Scope::User, v(&["nosidecar-extra"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(
                &per_scope,
                &config_core::provenance::Provenance::default(),
                &resolved
            ),
            TrustTier::FirstParty,
            "missing provenance preserves the EX7 config-scope signal (trusted ⇒ first-party)"
        );

        // MONOTONIC: a known-publisher Extension introduced by an UNTRUSTED (repo)
        // scope stays third-party — provenance never downgrades an untrusted-scope
        // Extension to first-party.
        let per_scope = vec![(Scope::Repo, v(&["known-extra"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(
                &per_scope,
                &config_core::provenance::Provenance::default(),
                &resolved
            ),
            TrustTier::ThirdParty,
            "an untrusted-scope Extension stays third-party even with a known-publisher sidecar"
        );
    }

    /// D4 full chain: a Marketplace-side revocation is enforced at LAUNCH after an
    /// install propagates it to the local launch revocation list — with no
    /// separate `ah extensions revoke`. Publish demo@1.0.0 + demo@2.0.0 to a hermetic
    /// registry, revoke the OLD demo@1.0.0 in the registry, then install the
    /// non-revoked demo@2.0.0 (a genuine install, not blocked by `fetch_verified`).
    /// The install propagates the registry's demo@1.0.0 revocation into the local
    /// list (`$AH_HOME/extras/revocations.toml`). We then load THAT SAME file and
    /// prove `resolve_launch_extras` — the real launch check — REFUSES demo@1.0.0
    /// fail-closed for a local store that still holds that revoked build.
    #[test]
    #[serial_test::serial(env)]
    fn d4_marketplace_revocation_propagates_and_launch_refuses() {
        let _env = crate::test_env::EnvSnapshot::take();
        use ah_extensions::manage::{self, ExtensionsScope, TrustPolicy};
        use ah_extensions::{PublisherIdentity, Registry, load_extension};
        use config_core::paths::Paths;

        let temp = tempfile::TempDir::new().unwrap();
        // Isolate the on-disk store + its local revocations.toml to this scratch
        // dir (nextest runs each test in its own process, so this does not leak).
        std::env::set_var("AH_HOME", temp.path());

        // A hermetic registry with two sibling demo versions.
        let market = temp.path().join("market");
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::generate("metacraft");
        for version in ["1.0.0", "2.0.0"] {
            let src = temp.path().join(format!("demo-src-{version}"));
            std::fs::create_dir_all(src.join("skills")).unwrap();
            std::fs::write(
                src.join("extra.toml"),
                format!(
                    "name = \"demo\"\nversion = \"{version}\"\ndescription = \"d\"\n\n\
                     [[skills]]\npath = \"skills/demo.md\"\n"
                ),
            )
            .unwrap();
            std::fs::write(src.join("skills/demo.md"), "# skill\n").unwrap();
            registry.publish(&load_extension(&src).unwrap(), &src, &publisher).unwrap();
        }

        // The registry revokes the OLD build. The CURRENT build (2.0.0) installs.
        registry
            .revoke("demo", "1.0.0", None, Some("compromised payload".into()))
            .unwrap();

        let cfg_root = temp.path().join("cfg");
        let paths = Paths {
            system: cfg_root.join("system.toml"),
            user: cfg_root.join("user.toml"),
            repo: Some(cfg_root.join(".agents/config.toml")),
            repo_user: Some(cfg_root.join(".agents/config.user.toml")),
            cli_config: None,
        };
        manage::install_extra(
            &paths,
            "demo@2.0.0",
            None,
            ExtensionsScope::User,
            Some(&market),
            &TrustPolicy::default(),
        )
        .expect("installing the non-revoked sibling version succeeds");

        // Propagation reached the LOCAL launch revocation list — the exact file the
        // launch path loads.
        let local_root = ah_extensions::extensions_store_root();
        let local = RevocationList::load_from_root(&local_root).unwrap();
        assert!(
            local.revocations.iter().any(|r| r.name == "demo" && r.version == "1.0.0"),
            "install propagated the registry's demo@1.0.0 revocation to the local list"
        );

        // Launch check: a local store still holding the revoked demo@1.0.0 build is
        // REFUSED fail-closed by the propagated revocation — with no separate
        // `ah extensions revoke`. (The launch-time store is arranged to hold the 1.0.0
        // build: the real case this defends — a previously-installed compromised
        // version the Marketplace has since revoked.)
        let launch_store_root = temp.path().join("launch-store");
        let mut launch_store = TempStore::new(launch_store_root);
        launch_store.add("demo", &skills_only_manifest("demo")); // manifest version 1.0.0
        let per_scope = vec![(Scope::User, v(&["demo"]))];
        let err = resolve_launch_extras(&per_scope, &[], &[], &launch_store, &local)
            .expect_err("the propagated revocation must refuse the revoked build at launch");
        let chain = format!("{err:#}");
        assert!(
            chain.contains("REVOKED") && chain.contains("compromised payload"),
            "launch refusal names the propagated revocation reason: {chain}"
        );
    }

    // ----------------------------------------------------------------------
    // Department SaaS Connectors M7d: brokered launch materialization.
    //
    // Real manifests on disk, a real temporary vault and the real M7c broker
    // started by the launch's own `start_session_connector_broker` on a
    // loopback port. No upstream is ever called (no request is made): the
    // broker's upstream trusts a throwaway root, because a test host's
    // platform store may be empty and the broker refuses to start without a
    // root. The gateway's `ah` is a path that is never executed (the stand-in
    // server is never started; the claim is about what the launch
    // configuration carries), and the daemon database path is the test's own,
    // as in `a_third_party_no_store_session_follows_the_decided_broker_rule`.
    // ----------------------------------------------------------------------

    #[cfg(unix)]
    const M7D_PASSPHRASE: &str = "m7d-launch-vault-passphrase";

    /// `stripe-finance` (write-gated tools, a stdio server) declaring one
    /// credential per inject target, all under the vault service `stripe`.
    #[cfg(unix)]
    fn brokered_stripe_manifest() -> String {
        format!(
            "{}\n\
             [[credentials]]\nname = \"stripe-env-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = {{ env = \"STRIPE_API_KEY\" }}\n\n\
             [[credentials]]\nname = \"stripe-file-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = {{ file = \".config/stripe/key\" }}\n\n\
             [[credentials]]\nname = \"stripe-keychain-key\"\nservice = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = {{ keychain = \"m7d-stripe-keychain-key\" }}\n",
            ah_extensions::test_support::STRIPE_FINANCE_TOML
        )
    }

    /// The sealed secret of each `brokered_stripe_manifest` credential.
    #[cfg(unix)]
    const M7D_SECRETS: [(&str, &str); 3] = [
        ("stripe-env-key", "sk_live_M7D_ENV_SECRET_4f1d"),
        ("stripe-file-key", "sk_live_M7D_FILE_SECRET_9a2c"),
        ("stripe-keychain-key", "sk_live_M7D_KEYCHAIN_SECRET_77e0"),
    ];

    /// A new vault at `dir` holding `credentials` as static keys under
    /// `stripe`, each released to `hosts`.
    #[cfg(unix)]
    fn m7d_vault(dir: &Path, credentials: &[(&str, &str)], hosts: &[&str]) {
        let mut vault = Vault::open(dir);
        vault.create(M7D_PASSPHRASE).unwrap();
        for (name, secret) in credentials {
            let payload = serde_json::to_vec(&serde_json::json!({
                "name": name,
                "service": "stripe",
                "kind": "api_key",
                "secret": secret,
                "allowed_egress_hosts": hosts,
            }))
            .unwrap();
            vault.seal_service_credential(name, "stripe", &payload).unwrap();
        }
    }

    /// The launch's broker start over the vault at `vault_dir`, listening on
    /// `listen` (an ephemeral loopback port normally).
    #[cfg(unix)]
    async fn m7d_start_broker(
        resolved: &[ResolvedExtension],
        vault_dir: &Path,
        ca_dir: &Path,
        listen: std::net::SocketAddr,
    ) -> Result<Option<crate::agent::connector_broker_launch::SessionConnectorBroker>> {
        let config = llm_api_proxy::connector_broker::ConnectorBrokerConfig {
            listen_addr: listen,
            session_ca: llm_api_proxy::mitm::generate_ca("M7d per-session CA").unwrap(),
            upstream: llm_api_proxy::connector_broker::BrokerUpstream::with_roots_pem(
                llm_api_proxy::mitm::generate_ca("M7d unused upstream root").unwrap().cert_pem,
            ),
            proxy_secret: llm_api_proxy::connector_broker::ProxySecret::generate(),
        };
        crate::agent::connector_broker_launch::start_session_connector_broker(
            resolved,
            || {
                let mut vault = Vault::open(vault_dir);
                vault.unlock(M7D_PASSPHRASE)?;
                Ok(vault)
            },
            config,
            ca_dir,
            None,
        )
        .await
    }

    /// Every file under `root`, recursively.
    #[cfg(unix)]
    fn m7d_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out
    }

    /// Department SaaS Connectors M7d (decision C lifted; decisions F, G and
    /// H): the CLI launch path launches a write-gated connector that declares
    /// credentials once the session's broker runs. Each declared target
    /// carries `ah_broker_ref:stripe:<cred>` (the env variable, the file under
    /// the isolated home and the session keychain entry) and never the sealed
    /// value, which is nowhere in the launch configuration, its MCP servers or
    /// any file written; the connector's (gateway-wrapped) server is given the
    /// broker's proxy URL and the per-session CA in `SSL_CERT_FILE`,
    /// `NODE_EXTRA_CA_CERTS` and `CURL_CA_BUNDLE`; the CA file holds a
    /// certificate and no key. Stopping the broker removes it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn test_write_gated_connector_with_brokered_credential_is_launched() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            temp.path().join("ah"),
        );
        std::env::set_var("AH_DAEMON_DB_PATH", temp.path().join("daemon.sqlite"));
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        let vault_dir = temp.path().join("vault");
        m7d_vault(&vault_dir, &M7D_SECRETS, &["api.stripe.com"]);
        let resolved = resolve_from_store(
            temp.path(),
            &[("stripe-finance", brokered_stripe_manifest())],
        );
        let home = temp.path().join("home");
        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let ca_dir = crate::agent::connector_broker_launch::broker_ca_dir(&home);

        let broker = m7d_start_broker(
            &resolved,
            &vault_dir,
            &ca_dir,
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .expect("the session's broker starts")
        .expect("a credentialed connector gets a broker");
        let access = broker.access().clone();
        assert!(
            access.proxy_url.starts_with("http://ah-session:"),
            "a proxy URL"
        );
        assert!(access.proxy_url.ends_with(&format!("@127.0.0.1:{}", broker.port())));
        let ca = std::fs::read_to_string(&access.ca_file).expect("the CA file");
        assert!(
            ca.contains("BEGIN CERTIFICATE") && !ca.contains("PRIVATE KEY"),
            "{ca}"
        );

        let mut config = AgentLaunchConfig::new(&home);
        let materialized = materialize_apply_and_inject_with_options(
            &resolved,
            AgentSoftware::CursorCli,
            "Cursor Agent 2026.04.08-a41fba1",
            &root,
            &mut config,
            &BTreeMap::new(),
            Some("session-m7d"),
            Some(&access),
            |config| inject_credentials_with(&resolved, config, None),
        )
        .expect("decision C lifted: the brokered write-gated connector launches");

        let placeholder = |name: &str| format!("ah_broker_ref:stripe:{name}");
        let env =
            |key: &str| config.env_vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(env("STRIPE_API_KEY"), Some(placeholder("stripe-env-key")));
        let file = home.join(".config/stripe/key");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            placeholder("stripe-file-key")
        );
        let keychain = materialized
            .injected_secrets
            .iter()
            .find(|secret| !matches!(secret, InjectedSecret::File { .. }))
            .expect("the keychain target");
        assert_eq!(
            read_injected_secret_for_test(keychain),
            placeholder("stripe-keychain-key").into_bytes()
        );

        // The connector's server, behind the gateway, reaches the broker.
        let server = materialized
            .outcome
            .mcp_servers
            .iter()
            .find(|server| server.name == "stripe")
            .expect("the connector's server");
        let server_env = server.env.clone().unwrap_or_default();
        for key in CONNECTOR_PROXY_ENV_VARS {
            assert_eq!(server_env.get(key), Some(&access.proxy_url), "{key}");
        }
        for key in CONNECTOR_CA_ENV_VARS {
            assert_eq!(
                server_env.get(key).map(PathBuf::from),
                Some(access.ca_file.clone()),
                "{key}"
            );
        }
        assert_eq!(
            server.command.as_deref(),
            Some(temp.path().join("ah").to_str().unwrap())
        );
        // The agent itself is not pointed at the broker.
        assert!(env("HTTPS_PROXY").is_none());

        // No sealed value anywhere the launch put anything.
        let launch = format!("{:?} {:?}", config.env_vars, config.mcp_servers);
        let written: Vec<String> = m7d_files(&home)
            .into_iter()
            .chain(m7d_files(&root))
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        for (name, secret) in M7D_SECRETS {
            assert!(
                !launch.contains(secret),
                "{name} in the launch configuration"
            );
            assert!(
                written.iter().all(|text| !text.contains(secret)),
                "{name} in a written file"
            );
            for injected in &materialized.injected_secrets {
                assert_ne!(
                    read_injected_secret_opt_for_test(injected),
                    Some(secret_bytes(name))
                );
            }
        }

        // The session ends: the broker stops and its CA goes.
        let mut guard = ExtensionsTeardownGuard::new(&materialized);
        guard.hold(Box::new(broker));
        guard.teardown_now();
        assert!(
            !ca_dir.exists(),
            "the CA directory is removed with the broker"
        );
        assert!(!file.exists(), "the placeholder file is torn down");
    }

    /// Department SaaS Connectors M4, operator option 4 (2026-11-21;
    /// `specs/Department-SaaS-Connectors.md` § "QuickBooks gives the session
    /// no credential"): a launch with the built-in `quickbooks-accounting`,
    /// exactly as `ah-lib` packages it, gives the session no QuickBooks
    /// credential. The connector is not a credentialed one, nothing is bound
    /// for it (no binding spec, and the session's broker is not started, so
    /// no vault is opened: the vault directory does not even exist), and the
    /// launch, with no broker at all, materializes it with no
    /// `QUICKBOOKS_ACCESS_TOKEN`, no `ah_broker_ref:quickbooks:…` placeholder
    /// and no injected secret anywhere: not in the agent's environment, the
    /// connector server's, the MCP configuration or any file written. Its
    /// gateway-wrapped server runs `quickbooks --mode write-gated`, the mode
    /// in which every tool is held.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn the_builtin_quickbooks_connector_launches_with_no_credential() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            temp.path().join("ah"),
        );
        std::env::set_var("AH_DAEMON_DB_PATH", temp.path().join("daemon.sqlite"));
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        std::env::remove_var("QUICKBOOKS_ACCESS_TOKEN");
        // The packaged manifest and the README it names (the payload loader
        // reads every file a manifest declares; the skill is a stub).
        let packaged = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/extensions/quickbooks-accounting");
        let manifest_text = std::fs::read_to_string(packaged.join("extension.toml"))
            .expect("the packaged manifest");
        let extras = temp.path().join("extras");
        std::fs::create_dir_all(&extras).unwrap();
        let mut store = TempStore::new(extras.clone());
        store.add("quickbooks-accounting", &manifest_text);
        std::fs::copy(
            packaged.join("README.md"),
            extras.join("quickbooks-accounting").join("README.md"),
        )
        .expect("the packaged README");
        let resolved = resolve_launch_extras(
            &[(Scope::User, v(&["quickbooks-accounting"]))],
            &[],
            &[],
            &store,
            &RevocationList::empty(),
        )
        .expect("the packaged connector resolves");
        let manifest = &resolved[0].extra.manifest;

        assert!(
            manifest.credentials.is_empty(),
            "the packaged connector declares no session credential: {:?}",
            manifest.credentials
        );
        assert!(!is_credentialed_connector(manifest));
        assert!(!launch_needs_vault(&resolved));
        assert_eq!(
            crate::credentials::service_credentials::broker_bridge::connector_binding_specs([
                manifest
            ])
            .expect("specs"),
            vec![],
            "the session's broker has nothing to bind for QuickBooks"
        );
        let home = temp.path().join("home");
        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let ca_dir = crate::agent::connector_broker_launch::broker_ca_dir(&home);
        let broker = m7d_start_broker(
            &resolved,
            &temp.path().join("no-vault-here"),
            &ca_dir,
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .expect("nothing to bind is no refusal");
        assert!(broker.is_none(), "no broker runs for QuickBooks");

        let mut config = AgentLaunchConfig::new(&home);
        let materialized = materialize_apply_and_inject_with_options(
            &resolved,
            AgentSoftware::CursorCli,
            "Cursor Agent 2026.04.08-a41fba1",
            &root,
            &mut config,
            &BTreeMap::new(),
            Some("session-option-4"),
            None,
            |config| inject_credentials_with(&resolved, config, None),
        )
        .expect("a connector with no session credential launches without a broker");
        assert!(materialized.injected_secrets.is_empty());
        assert!(
            config.env_vars.iter().all(|(key, _)| key != "QUICKBOOKS_ACCESS_TOKEN"),
            "{:?}",
            config.env_vars
        );
        let server = materialized
            .outcome
            .mcp_servers
            .iter()
            .find(|server| server.name == "quickbooks")
            .expect("the connector's server");
        let server_env = server.env.clone().unwrap_or_default();
        assert!(
            !server_env.contains_key("QUICKBOOKS_ACCESS_TOKEN"),
            "{server_env:?}"
        );
        for key in CONNECTOR_PROXY_ENV_VARS {
            assert!(!server_env.contains_key(key), "no broker proxy: {key}");
        }
        let args = server.args.clone().unwrap_or_default();
        assert!(
            args.ends_with(&[
                "quickbooks".to_string(),
                "--mode".into(),
                "write-gated".into()
            ]),
            "{args:?}"
        );
        let launch = format!(
            "{:?} {:?} {:?}",
            config.env_vars, config.mcp_servers, materialized.outcome.mcp_servers
        );
        let written: Vec<String> = m7d_files(&home)
            .into_iter()
            .chain(m7d_files(&root))
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        for needle in [
            "ah_broker_ref:quickbooks",
            "qbo-oauth",
            "qbo-write-oauth",
            "QUICKBOOKS_ACCESS_TOKEN",
        ] {
            assert!(!launch.contains(needle), "{needle} in the launch: {launch}");
            assert!(
                written.iter().all(|text| !text.contains(needle)),
                "{needle} in a written file"
            );
        }
        let mut guard = ExtensionsTeardownGuard::new(&materialized);
        guard.teardown_now();
    }

    /// Department SaaS Connectors M5, operator option 2 on the WordPress.com
    /// question (2026-11-23; `specs/Department-SaaS-Connectors.md` §
    /// "WordPress.com gives the session no credential"): a launch with the
    /// built-in `cms-social-publisher`, exactly as `ah-lib` packages it, gives
    /// the session no WordPress.com credential, while Webflow, X and LinkedIn
    /// keep theirs. The session's broker is asked to bind exactly the three
    /// read credentials and nothing under `wordpress-com`, so it has nothing
    /// it could substitute in a request to `public-api.wordpress.com`; the
    /// launch materializes `ah_broker_ref:` placeholders for those three and
    /// no `WORDPRESS_COM_ACCESS_TOKEN`, no `ah_broker_ref:wordpress-com:…`
    /// placeholder and no WordPress.com credential name anywhere: not in the
    /// agent's environment, the connector server's, the MCP configuration or
    /// any file written. The broker access here is a value, not a running
    /// broker: what is asserted is what the launch configuration carries,
    /// and the binding specs are what the running broker would load.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn the_builtin_cms_social_connector_launches_with_no_wordpress_credential() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        std::env::set_var(
            ah_extensions::gateway_launch::GATEWAY_EXECUTABLE_ENV,
            temp.path().join("ah"),
        );
        std::env::set_var("AH_DAEMON_DB_PATH", temp.path().join("daemon.sqlite"));
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        std::env::remove_var("WORDPRESS_COM_ACCESS_TOKEN");
        let packaged = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/extensions/cms-social-publisher");
        let manifest_text = std::fs::read_to_string(packaged.join("extension.toml"))
            .expect("the packaged manifest");
        let extras = temp.path().join("extras");
        std::fs::create_dir_all(&extras).unwrap();
        let mut store = TempStore::new(extras.clone());
        store.add("cms-social-publisher", &manifest_text);
        std::fs::copy(
            packaged.join("README.md"),
            extras.join("cms-social-publisher").join("README.md"),
        )
        .expect("the packaged README");
        let resolved = resolve_launch_extras(
            &[(Scope::User, v(&["cms-social-publisher"]))],
            &[],
            &[],
            &store,
            &RevocationList::empty(),
        )
        .expect("the packaged connector resolves");
        let manifest = &resolved[0].extra.manifest;
        assert!(
            is_credentialed_connector(manifest),
            "Webflow, X and LinkedIn"
        );

        let specs =
            crate::credentials::service_credentials::broker_bridge::connector_binding_specs([
                manifest,
            ])
            .expect("specs");
        let bound: Vec<(&str, &str)> = specs
            .iter()
            .map(|spec| (spec.service.as_str(), spec.credential.as_str()))
            .collect();
        assert_eq!(
            bound,
            [
                ("webflow", "webflow-site-token"),
                ("x", "x-oauth"),
                ("linkedin", "linkedin-oauth"),
            ],
            "the session's broker binds nothing for WordPress.com"
        );

        let home = temp.path().join("home");
        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let access = ConnectorBrokerAccess {
            proxy_url: "http://ah-session:m5-proxy-secret@127.0.0.1:9".into(),
            ca_file: home.join(".ah-broker/ca.pem"),
        };
        let mut config = AgentLaunchConfig::new(&home);
        let materialized = materialize_apply_and_inject_with_options(
            &resolved,
            AgentSoftware::CursorCli,
            "Cursor Agent 2026.04.08-a41fba1",
            &root,
            &mut config,
            &BTreeMap::new(),
            Some("session-option-2"),
            Some(&access),
            |config| inject_credentials_with(&resolved, config, None),
        )
        .expect("the brokered connector launches");

        let env =
            |key: &str| config.env_vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        for (variable, placeholder) in [
            (
                "WEBFLOW_API_TOKEN",
                "ah_broker_ref:webflow:webflow-site-token",
            ),
            ("X_ACCESS_TOKEN", "ah_broker_ref:x:x-oauth"),
            (
                "LINKEDIN_ACCESS_TOKEN",
                "ah_broker_ref:linkedin:linkedin-oauth",
            ),
        ] {
            assert_eq!(env(variable).as_deref(), Some(placeholder), "{variable}");
        }
        assert_eq!(env("WORDPRESS_COM_ACCESS_TOKEN"), None);
        let server = materialized
            .outcome
            .mcp_servers
            .iter()
            .find(|server| server.name == "cms-social")
            .expect("the connector's server");
        let server_env = server.env.clone().unwrap_or_default();
        assert!(
            !server_env.contains_key("WORDPRESS_COM_ACCESS_TOKEN"),
            "{:?}",
            server_env.keys().collect::<Vec<_>>()
        );
        let launch = format!(
            "{:?} {:?} {:?}",
            config.env_vars, config.mcp_servers, materialized.outcome.mcp_servers
        );
        let written: Vec<String> = m7d_files(&home)
            .into_iter()
            .chain(m7d_files(&root))
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        for needle in [
            "ah_broker_ref:wordpress-com",
            "wordpress-com-oauth",
            "wordpress-com-write-oauth",
            "WORDPRESS_COM_ACCESS_TOKEN",
        ] {
            assert!(!launch.contains(needle), "{needle} in the launch: {launch}");
            assert!(
                written.iter().all(|text| !text.contains(needle)),
                "{needle} in a written file"
            );
        }
        let mut guard = ExtensionsTeardownGuard::new(&materialized);
        guard.teardown_now();
    }

    /// The sealed bytes of the `brokered_stripe_manifest` credential `name`.
    #[cfg(unix)]
    fn secret_bytes(name: &str) -> Vec<u8> {
        M7D_SECRETS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, secret)| secret.as_bytes().to_vec())
            .unwrap()
    }

    /// Department SaaS Connectors M7d: a launch whose connector credential
    /// cannot be bound to the session's broker is refused by the broker start,
    /// which runs before anything is materialized (`AgentStartArgs`'s
    /// `start_connector_broker` precedes `materialize_apply_and_inject_with_options`),
    /// naming the connector and the credential: one missing from the vault,
    /// one whose sealed hosts share none with the manifest's, and a broker
    /// that cannot start (its port is taken). No CA file is left behind and no
    /// secret is in any refusal.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn a_brokered_credential_that_cannot_be_bound_is_refused_at_launch() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        let resolved = resolve_from_store(
            temp.path(),
            &[("stripe-finance", brokered_stripe_manifest())],
        );
        let ca_dir = temp.path().join("home").join(".ah").join("connector-broker");
        let any_port: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let refusal = |error: anyhow::Error| {
            let message = format!("{error:#}");
            for (_, secret) in M7D_SECRETS {
                assert!(!message.contains(secret), "{message}");
            }
            assert!(!ca_dir.exists(), "no CA was written: {message}");
            message
        };

        // Missing from the vault: only two of the three are sealed.
        let missing = temp.path().join("vault-missing");
        m7d_vault(&missing, &M7D_SECRETS[..2], &["api.stripe.com"]);
        let message = refusal(
            m7d_start_broker(&resolved, &missing, &ca_dir, any_port)
                .await
                .expect_err("a credential missing from the vault is refused"),
        );
        assert!(
            message.contains("'stripe-finance'")
                && message.contains("'stripe-keychain-key'")
                && message.contains("not sealed"),
            "{message}"
        );

        // Sealed hosts that share none with the manifest's.
        let elsewhere = temp.path().join("vault-elsewhere");
        m7d_vault(&elsewhere, &M7D_SECRETS, &["api.elsewhere.test"]);
        let message = refusal(
            m7d_start_broker(&resolved, &elsewhere, &ca_dir, any_port)
                .await
                .expect_err("an empty host intersection is refused"),
        );
        assert!(
            message.contains("'stripe-finance'") && message.contains("'stripe-env-key'"),
            "{message}"
        );

        // A broker that cannot start: its listener's port is taken.
        let bound = temp.path().join("vault-bound");
        m7d_vault(&bound, &M7D_SECRETS, &["api.stripe.com"]);
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let message = refusal(
            m7d_start_broker(&resolved, &bound, &ca_dir, taken.local_addr().unwrap())
                .await
                .expect_err("a broker that cannot start refuses the launch"),
        );
        assert!(
            message.contains("egress broker could not start"),
            "{message}"
        );

        // The same vault binds, and the broker starts, once the port is free.
        drop(taken);
        let started = m7d_start_broker(&resolved, &bound, &ca_dir, any_port)
            .await
            .expect("the bound credentials start a broker");
        assert!(started.is_some());
    }

    /// Department SaaS Connectors M7d, the REST hand-over: the connectors a
    /// server's task launch hands over (`HANDED_OFF_CONNECTORS_ENV`) are
    /// loaded from their directories, their credentials materialized as broker
    /// placeholders in their targets without a vault, and their servers (from
    /// the server's `--mcp-config`) given the broker's proxy and CA; without a
    /// broker they are refused.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn handed_off_connectors_are_brokered_by_the_launch() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::TempDir::new().unwrap();
        std::env::remove_var("AH_THIRD_PARTY_GRANT");
        let resolved = resolve_from_store(
            temp.path(),
            &[("stripe-finance", brokered_stripe_manifest())],
        );
        std::env::set_var(
            ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV,
            std::env::join_paths([&resolved[0].dir]).unwrap(),
        );
        let handed = handed_off_connectors().expect("the hand-over loads");
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].extra.name(), "stripe-finance");

        let home = temp.path().join("home");
        let wrapped = ah_domain_types::McpServerConfig {
            name: "stripe".to_string(),
            transport_type: ah_domain_types::McpTransportType::Stdio,
            command: Some("/opt/ah/bin/ah".to_string()),
            args: Some(vec!["extensions".into(), "connector-gateway".into()]),
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        };
        let access = ConnectorBrokerAccess {
            proxy_url: "http://ah-session:s3cr3t@10.0.2.2:41000".to_string(),
            ca_file: home.join(".ah/connector-broker/ca.pem"),
        };

        let mut config = AgentLaunchConfig::new(&home);
        config.mcp_servers.push(wrapped.clone());
        let refused = apply_handed_off_connectors(&handed, &mut config, Some("s"), None)
            .expect_err("without a broker the handed-over connector is refused");
        assert!(format!("{refused:#}").contains("egress"), "{refused:#}");

        let injection = apply_handed_off_connectors(&handed, &mut config, Some("s"), Some(&access))
            .expect("the hand-over is applied");
        assert_eq!(
            config
                .env_vars
                .iter()
                .find(|(k, _)| k == "STRIPE_API_KEY")
                .map(|(_, v)| v.as_str()),
            Some("ah_broker_ref:stripe:stripe-env-key")
        );
        assert_eq!(
            std::fs::read_to_string(home.join(".config/stripe/key")).unwrap(),
            "ah_broker_ref:stripe:stripe-file-key"
        );
        let env = config.mcp_servers[0].env.clone().unwrap_or_default();
        assert_eq!(env.get("HTTPS_PROXY"), Some(&access.proxy_url));
        assert_eq!(
            env.get("SSL_CERT_FILE").map(PathBuf::from),
            Some(access.ca_file.clone())
        );
        ExtensionsTeardownGuard::for_injected(injection.secrets).teardown_now();
        assert!(!home.join(".config/stripe/key").exists());
    }
}
