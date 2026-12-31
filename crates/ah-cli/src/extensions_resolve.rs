// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Effective-Extension-set resolution for the CLI launch seam.
//!
//! The LIVE launch resolution is the **EX12 enablement resolver**
//! ([`resolve_enablement`]): over the merged `extensions` fragment (EX11 key model
//! `extensions.<name>.enabled`), it produces the effective set = union base +
//! `--with`/`--without` + disabled/entitlement clamps + `affects_sessions`
//! routing. The `ah` CLI local launch path
//! ([`crate::agent::extensions_launch::resolve_launch_enablement`]) uses it directly,
//! off the EX3 `[extensions] default` array model.
//!
//! The EX3 monotonic policy **floor** ([`compose_layered_default_with_floor`])
//! is NOT retired: because configuration arrays merge wholesale, the floor is
//! still the live self-grant protection for the file-based `[extensions] default`
//! array, which the launch path bridges into the `enabled` key model under the
//! floor before running the resolver. Its `resolve_extras` union/override helper
//! is reused by both the EX12 [`resolve_enablement`] and the EX14 per-role
//! resolver, so the union/override/dedup semantics have one definition.
//!
//! The floor implementation lives in [`ah_extensions::floor`] and the resolver in
//! [`ah_extensions::enablement`] so the CLI, the launch path, and the REST server
//! share one definition; this module re-exports them for the
//! `ah_cli::extensions_resolve` path used across the EX3/EX4/EX12 tests and the
//! launch seam.

pub use ah_extensions::enablement::{
    DisabledExclusion, EntitlementRefusal, ExtensionFacts, ResolvedEnablement, resolve_enablement,
};
pub use ah_extensions::floor::{
    EXTENSIONS_DEFAULT_KEY, ExtensionClampDiagnostic, LayeredDefault,
    compose_layered_default_with_floor, compose_layered_default_with_floor_in,
    layered_default_contributions, ref_identity, resolve_extras,
};

/// Name a configuration layer of `config` for an enablement diagnostic: its
/// scope tag, plus where it came from when it has a location (a file path, the
/// workspace file's source, the DB workspace layer's database or server, the
/// built-in Extensions' references) — the same location `ah config --explain`
/// prints.
pub fn scope_describer(
    config: &crate::config::ConfigResult,
) -> impl Fn(config_core::Scope) -> String + '_ {
    move |scope| match crate::config_commands::layer_origin(config, scope) {
        Some(origin) => format!("{} scope ({origin})", scope.policy_tag()),
        None => format!("{} scope", scope.policy_tag()),
    }
}

/// The `--ah-lib` / `--ah-lib-overlay` global flags of this invocation, as the
/// `ah` binary parsed them (`(base, overlay)`). Set once by `main`; unset in
/// every library use, which then resolves built-ins from configuration alone.
///
/// A process-wide value because the configuration resolutions that need it
/// (every [`crate::config::load_config`], including the ones a launch makes
/// long after argument parsing) do not receive the parsed `Cli`, and the
/// flags are the invoking user's own input for the whole process.
static COMMAND_LINE_AH_LIB: std::sync::OnceLock<(
    Option<std::path::PathBuf>,
    Option<std::path::PathBuf>,
)> = std::sync::OnceLock::new();

/// Record this invocation's `--ah-lib` / `--ah-lib-overlay` flags for
/// built-in Extension resolution ([`builtin_ah_lib`]). The first call wins;
/// `main` makes it once, right after parsing.
pub fn set_command_line_ah_lib(
    base: Option<std::path::PathBuf>,
    overlay: Option<std::path::PathBuf>,
) {
    let _ = COMMAND_LINE_AH_LIB.set((base, overlay));
}

/// The ah-lib chain built-in Extensions resolve through
/// (`specs/Extensions.md` §"Built-in Extensions"): each of the base and the
/// overlay is the command line's flag when given — the invoking user's own
/// input, as the `ah-lib` assets everywhere else rank it
/// (`Cli::ah_lib_with_config`) — else the value a **trusted** configuration
/// layer sets ([`ah_extensions::builtin::trusted_ah_lib`]); an untrusted layer's
/// value is never used.
pub fn builtin_ah_lib(
    resolved: &serde_json::Value,
    provenance: &config_core::provenance::Provenance,
) -> ah_lib_loader::AhLib {
    let configured = ah_extensions::builtin::trusted_ah_lib(resolved, provenance);
    let Some((base, overlay)) = COMMAND_LINE_AH_LIB.get() else {
        return configured;
    };
    if base.is_none() && overlay.is_none() {
        return configured;
    }
    // `trusted_ah_lib` fills an unconfigured base from packaged discovery,
    // which `new_quiet` repeats for a `None` base here.
    let configured_base = configured.base_path().map(std::path::Path::to_path_buf);
    let configured_overlay = configured.overlay_path().map(std::path::Path::to_path_buf);
    ah_lib_loader::AhLib::new_quiet(
        base.clone().or(configured_base),
        overlay.clone().or(configured_overlay),
    )
}

/// The Extension store a command resolves names in: the installed store with
/// the built-in Extensions of the ah-lib chain [`builtin_ah_lib`] selects
/// beneath it ("installed by default"; `specs/Extensions.md` §"Built-in
/// Extensions").
///
/// `installed_roots` are searched highest priority first.
pub fn resolution_store_over(
    config: &crate::config::ConfigResult,
    installed_roots: Vec<std::path::PathBuf>,
) -> ah_extensions::builtin::InstalledWithBuiltins {
    resolution_store_in(&config.resolved_json, &config.provenance, installed_roots)
}

/// [`resolution_store_over`] from the parts of a resolved configuration, for a
/// caller that holds a [`config_core::Resolved`] rather than a
/// [`crate::config::ConfigResult`] (`ah task create`).
pub fn resolution_store_in(
    resolved: &serde_json::Value,
    provenance: &config_core::provenance::Provenance,
    installed_roots: Vec<std::path::PathBuf>,
) -> ah_extensions::builtin::InstalledWithBuiltins {
    let ah_lib = builtin_ah_lib(resolved, provenance);
    ah_extensions::builtin::InstalledWithBuiltins::new(installed_roots, &ah_lib)
}

/// [`resolution_store_over`] the default installed roots
/// (`$AH_HOME/extensions`, and the legacy `extras/`).
pub fn resolution_store(
    config: &crate::config::ConfigResult,
) -> ah_extensions::builtin::InstalledWithBuiltins {
    resolution_store_over(config, ah_extensions::store::extensions_store_roots())
}

/// Write the on-disk copies of the built-in Extensions compiled into this
/// binary into `$AH_HOME/cache/builtin-extensions`, best effort.
///
/// `ah sandbox` calls this before it starts its workload: in the static
/// posture the workload's `$AH_HOME` is read-only, and when the workload is
/// another `ah` launch, the built-ins its launch resolves (a default-enabled
/// one is in every launch's set) could otherwise not be written, refusing the
/// launch for an Extension the user never chose. A built-in an ah-lib overlay
/// or base supplies resolves to that directory and needs no copy; the
/// embedded tier is the same bytes whichever chain the workload's
/// configuration selects, so its copies serve every chain.
pub fn prewarm_builtin_extensions() {
    let catalog =
        ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
    for problem in catalog.materialize_embedded() {
        tracing::debug!(problem = %problem, "built-in Extension not pre-written");
    }
}

/// The Extensions a configuration makes effective before any per-task
/// override or entitlement check: the merged `extensions.<name>.enabled = true`
/// keys (the built-in defaults among them) together with the `[extensions]
/// default` lists, the latter composed under the monotonic policy floor exactly
/// as a launch composes them, minus every admin-disabled Extension. Name-sorted.
///
/// This is the set `ah extensions enable|disable` checks the final
/// enablement-resolution step against, and the one `ah extensions list`
/// reports as enabled.
pub fn configured_effective_names(
    merged: &serde_json::Value,
    provenance: &config_core::provenance::Provenance,
    store: &dyn ah_extensions::store::ExtensionStore,
) -> Vec<String> {
    let per_scope = layered_default_contributions(provenance);
    let composed = compose_layered_default_with_floor_in(&per_scope, provenance, |reference| {
        store
            .extension_dir(&ah_extensions::store::ref_name(reference)?)
            .and_then(|dir| ah_extensions::load_extension(&dir).ok())
            .map(|extra| extra.is_privileged())
    });
    let mut names = ah_extensions::fragment::effective_enabled_set(merged);
    let disabled = ah_extensions::fragment::disabled_extensions(merged);
    for reference in &composed.effective {
        let name = ref_identity(reference);
        if !disabled.contains_key(&name) {
            names.insert(name);
        }
    }
    names.into_iter().collect()
}

pub use ah_extensions::with_selection::{
    WithSelectionError, describe_known_extensions, expand_connector_selection,
    expand_connector_selection_in,
};

/// Expand the `--with` references `references` (bare `name[@version]`) of a
/// launch into the references to put in the effective set: a requested SaaS
/// connector or department preset also brings its transitive `depends_on`
/// Extensions (`finance-suite` enables `stripe-finance`,
/// `quickbooks-accounting`, … and the practice they build on), and an unknown
/// name fails closed with the Extensions that do exist.
///
/// This is the one `--with <connector>` expansion shared by `ah claude|codex|…
/// --with`, `ah agent start --with`, `ah task create --with` and `ah workspace
/// init --with`; `store` is the store the launch resolves names in
/// ([`resolution_store`]). See [`ah_extensions::with_selection`] for the ordering,
/// deduplication and cycle rules.
pub fn expand_with_references(
    references: &[String],
    store: &dyn ah_extensions::store::ExtensionStore,
) -> Result<Vec<String>, WithSelectionError> {
    expand_connector_selection_in(references, store)
}

/// [`expand_with_references`] over raw `--with` flag values
/// (`name[@version][:key=value[,key=value…]]`): the inline per-task option
/// suffix is parsed and dropped (it rides the materialization option map, not
/// the set), and a malformed selector is an error.
///
/// # Errors
///
/// A malformed selector, an unknown Extension or a missing dependency, each
/// naming the offending `--with` entry.
pub fn expand_with_flags(
    with: &[String],
    store: &dyn ah_extensions::store::ExtensionStore,
) -> anyhow::Result<Vec<String>> {
    let mut references = Vec::with_capacity(with.len());
    for entry in with {
        let selector = ah_extensions::parse_with_selector(entry)
            .map_err(|message| anyhow::anyhow!(message))?;
        references.push(selector.reference);
    }
    expand_with_references(&references, store).map_err(anyhow::Error::new)
}
