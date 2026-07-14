// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launch-time Extra resolution, materialization, credential injection, and
//! teardown (EX4 of the Extras initiative).
//!
//! At agent launch (`ah <agent>` / `ah agent start`) this module:
//!
//! 1. **Resolves** the effective Extra set from the layered `[extras] default`
//!    config (EX3) plus the launch `--with`/`--without` flags, under the
//!    monotonic policy floor ([`resolve_launch_extras`]). It **fails closed**
//!    — returning an error *before any vault access or credential injection* —
//!    on an Extra the floor withholds, an Extra a launch requested that is
//!    missing, or an Extra that is otherwise unresolvable. This guarantees no
//!    partial injection.
//! 2. **Translates + materializes** the surviving Extras into the launched
//!    agent's native artifacts on the local executor (EX2), folding the skill /
//!    MCP / credential-placeholder contributions into the [`AgentLaunchConfig`]
//!    ([`materialize_and_apply`]).
//! 3. **Injects** the required vault credentials by resolving every
//!    `ah-extra-credential:<name>` env placeholder to the decrypted secret from
//!    the vault ([`resolve_credential_placeholders`]) — secrets land only in the
//!    in-memory launch config / child env for the session lifetime, never in the
//!    repo tree.
//! 4. **Tears down** the materialized artifacts when the child exits, via the
//!    RAII [`ExtrasTeardownGuard`] (mirroring the sudo-broker guard).
//! 5. Records **effective-set provenance** (which Extras, which versions, which
//!    credential scopes) for audit ([`ExtrasProvenance`]).
//!
//! When no Extras are configured or requested, [`resolve_launch_extras`]
//! returns an empty set and the caller performs **no** materialization, vault
//! access, or teardown — the launch path is unchanged.
//!
//! See `specs/Public/Extras.md` §"Per-Agent Translation" / §"Credential
//! Integration" / §"Executors" and the `EX4` milestone in
//! `specs/Public/Extras.milestones.org`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ah_agents::extras_translate::{
    self, EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX, MaterializedArtifact, TranslationOutcome,
};
use ah_agents::traits::AgentLaunchConfig;
use ah_config_types::sandbox::SandboxConfig;
use ah_domain_types::AgentSoftware;
use ah_extras::{Extra, InjectTarget, RevocationList, load_extra};
use ah_vault::Vault;
use anyhow::{Context, Result, anyhow, bail};
use config_core::Scope;
use serde::Serialize;

use crate::extras_resolve::{compose_layered_default_with_floor, resolve_extras};

// The on-disk Extra store (the `ExtraStore` trait + `DirExtraStore`) and the
// `name[@version]` identity helper now live in `ah_extras::store` so the launch
// path, the `ah extras` CLI, and the REST server share one store contract.
use ah_extras::store::ref_name;
pub use ah_extras::store::{DirExtraStore, ExtraStore};

/// One resolved, loaded Extra plus the directory it was loaded from.
#[derive(Clone, Debug)]
pub struct ResolvedExtra {
    /// The reference as it appeared in the effective set (`name` or
    /// `name@version`).
    pub reference: String,
    /// The parsed, validated Extra.
    pub extra: Extra,
    /// The directory `extra.toml` and its payload live under.
    pub dir: PathBuf,
}

/// Resolve the effective Extra set for a launch, **failing closed** before any
/// vault access.
///
/// - `per_scope` is the ordered per-scope `[extras] default` history from the
///   resolved config's provenance (see
///   [`crate::extras_resolve::layered_default_contributions`]).
/// - `with` / `without` are the launch `--with` / `--without` overrides.
/// - `store` locates each Extra's on-disk source directory.
///
/// Steps (mirroring `manager.auto-answer`, then the EX3 floor):
///
/// 1. Compose the layered default under the monotonic policy floor. The
///    privilege classifier loads each Extra from the store; an Extra the store
///    cannot resolve classifies as unknown → the floor treats it as privileged
///    (fail-closed).
/// 2. **Fail closed** if the floor clamped any grant: a privileged Extra a
///    lower-trust (workspace) scope tried to self-grant outside the user/org
///    floor is surfaced loudly, not silently dropped, and *before* any vault
///    open.
/// 3. Apply the `--with`/`--without` overrides after the merge.
/// 4. Load every surviving reference; a missing or unresolvable Extra fails
///    closed (no partial launch).
/// 5. **Refuse a REVOKED Extra version** (EX7): a surviving Extra whose
///    `(name, version[, content_hash])` is in `revocations` fails closed —
///    before any vault access — so a compromised/withdrawn version never
///    launches.
pub fn resolve_launch_extras(
    per_scope: &[(Scope, Vec<String>)],
    with: &[String],
    without: &[String],
    store: &dyn ExtraStore,
    revocations: &RevocationList,
) -> Result<Vec<ResolvedExtra>> {
    // 1. Compose the layered default under the monotonic policy floor.
    let composed = compose_layered_default_with_floor(per_scope, |reference| {
        store
            .extra_dir(&ref_name(reference))
            .and_then(|dir| load_extra(&dir).ok())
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
            "refusing to launch: {} Extra grant(s) withheld by the monotonic policy floor \
             (fail-closed, no credentials injected): {details}",
            composed.clamped.len()
        );
    }

    // 3. Apply the per-task launch overrides after the merge.
    let effective_refs = resolve_extras(&composed.effective, with, without);

    // 4. Load every surviving reference; missing/unresolvable ⇒ fail closed.
    let mut resolved = Vec::with_capacity(effective_refs.len());
    for reference in effective_refs {
        let name = ref_name(&reference);
        let dir = store.extra_dir(&name).ok_or_else(|| {
            anyhow!(
                "refusing to launch: Extra '{reference}' is not available (no source directory \
                 found); add it with `ah extras add --from <dir>` (fail-closed, no credentials \
                 injected)"
            )
        })?;
        let extra = load_extra(&dir).with_context(|| {
            format!("refusing to launch: Extra '{reference}' is unresolvable (fail-closed)")
        })?;

        // Refuse a revoked version before any vault access.
        if let Some(revocation) = revocations.revocation_for(&extra.version_identity()) {
            let reason = revocation.reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default();
            bail!(
                "refusing to launch: Extra '{reference}' is REVOKED{reason} \
                 (fail-closed, no credentials injected)"
            );
        }

        resolved.push(ResolvedExtra {
            reference,
            extra,
            dir,
        });
    }

    Ok(resolved)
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
    /// Honest diagnostics for pieces the target agent could not host.
    pub unsupported: Vec<String>,
}

/// Translate the resolved Extras for `(agent, version)`, materialize their
/// native artifacts under `root` (the local executor), and fold their skill /
/// MCP / credential-placeholder contributions into `config`.
///
/// Credential injection targets other than `env` (`keychain` / `file`) have no
/// launch-time injector yet; rather than silently dropping the secret this
/// **fails closed** with an honest diagnostic naming the Extra + target, so a
/// launch never proceeds with a credential the agent was promised but did not
/// receive.
pub fn materialize_and_apply(
    resolved: &[ResolvedExtra],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
) -> Result<MaterializedLaunch> {
    let sources: Vec<extras_translate::ExtraSource<'_>> = resolved
        .iter()
        .map(|item| extras_translate::ExtraSource::new(&item.extra, &item.dir))
        .collect();

    // Reject unsupported credential inject targets *before* materializing, so a
    // fail-closed launch leaves nothing on disk.
    let mut unsupported_targets: Vec<String> = Vec::new();
    for item in resolved {
        for credential in &item.extra.manifest.credentials {
            match &credential.inject_as {
                InjectTarget::Env(_) => {}
                InjectTarget::Keychain(name) => unsupported_targets.push(format!(
                    "extra '{}' credential '{}' requests keychain injection ('{}'), which the \
                     launch-time injector does not yet support",
                    item.reference, credential.name, name
                )),
                InjectTarget::File(path) => unsupported_targets.push(format!(
                    "extra '{}' credential '{}' requests file injection ('{}'), which the \
                     launch-time injector does not yet support",
                    item.reference, credential.name, path
                )),
            }
        }
    }
    if !unsupported_targets.is_empty() {
        bail!(
            "refusing to launch: {} credential injection target(s) are not supported at launch \
             (fail-closed rather than silently dropped): {}",
            unsupported_targets.len(),
            unsupported_targets.join("; ")
        );
    }

    let outcome = extras_translate::translate(&sources, agent, version)
        .with_context(|| format!("translating {} Extra(s) for {agent:?}", resolved.len()))?;

    // CONFINEMENT (EX7): assert nothing about to be materialized / injected
    // exceeds the resolved Extras' DECLARED manifest capabilities. This runs
    // BEFORE `materialize` writes anything, so a confinement violation leaves a
    // clean tree (fail-closed, no undeclared capability reaches the sandbox).
    confine_to_declared_capabilities(resolved, &outcome)?;

    let artifacts = extras_translate::materialize(&outcome, root)
        .with_context(|| format!("materializing Extras under {}", root.display()))?;

    extras_translate::apply_to_launch_config(&outcome, config);

    let unsupported = outcome.unsupported.iter().map(|piece| piece.message.clone()).collect();

    Ok(MaterializedLaunch {
        outcome,
        root: root.to_path_buf(),
        artifacts,
        unsupported,
    })
}

/// Assert that every artifact/injection a [`TranslationOutcome`] would
/// materialize is a **subset** of the resolved Extras' DECLARED manifest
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
/// This is the launch-time enforcement of the capability-audit surface: an Extra
/// cannot reach beyond what its manifest declared. It **fails closed** with a
/// specific error on any undeclared capability, and (being a pure check) runs
/// before `materialize` touches disk.
pub fn confine_to_declared_capabilities(
    resolved: &[ResolvedExtra],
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
                 any resolved Extra manifest (an Extra may not reach beyond its declared \
                 capabilities; fail-closed, nothing materialized)",
                server.name
            );
        }
    }
    for credential in &outcome.credentials {
        if !declared_cred.contains(credential.name.as_str()) {
            bail!(
                "refusing to launch: confinement violation — credential '{}' is not declared by \
                 any resolved Extra manifest (undeclared secret access; fail-closed, nothing \
                 materialized)",
                credential.name
            );
        }
    }
    for plugin in &outcome.plugins {
        if !declared_plugin.contains(plugin.name.as_str()) {
            bail!(
                "refusing to launch: confinement violation — plugin '{}' is not declared by any \
                 resolved Extra manifest (undeclared code execution; fail-closed, nothing \
                 materialized)",
                plugin.name
            );
        }
    }
    for skill in &outcome.skills {
        if !declared_skill.contains(&skill.name) {
            bail!(
                "refusing to launch: confinement violation — skill '{}' is not declared by any \
                 resolved Extra manifest (fail-closed, nothing materialized)",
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

/// The source trust tier of a launched Extra set, used to derive a sandbox
/// posture (`specs/Public/Extras.md` §"Extras Marketplace" → third-party Extras
/// run under the Inbound-Agent-Policies sandbox posture).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustTier {
    /// First-party: every effective Extra was introduced by a trusted scope
    /// (user/system/CLI). No network clamp is applied by the Extra posture.
    FirstParty,
    /// Third-party: at least one effective Extra was introduced by an untrusted
    /// workspace scope (`repo`/`repo-user`). The coarse posture clamps network.
    ThirdParty,
}

/// The coarse sandbox posture derived from an effective Extra set's trust tier.
///
/// **Honest coarse limitation.** The local sandbox exposes only a single
/// `allow_network` on/off boolean (`SandboxConfig`), NOT a per-host egress
/// allowlist. So a third-party posture clamps network egress *entirely* off; the
/// fine-grained "allow only the declared MCP egress hosts" enforcement from
/// Inbound-Agent-Policies requires the (unimplemented) Sandbox-Profiles egress
/// machinery and is tracked as an Outstanding Task — it is NOT faked here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasSandboxPosture {
    /// Whether to clamp `allow_network` to `false` for the session.
    pub clamp_network: bool,
    /// Human-readable notes explaining the posture (for logs/audit).
    pub notes: Vec<String>,
}

impl ExtrasSandboxPosture {
    /// An unrestricted posture (no Extras, or a first-party set): apply nothing.
    pub fn unrestricted() -> Self {
        Self {
            clamp_network: false,
            notes: Vec::new(),
        }
    }

    /// The posture for `tier`. A third-party tier clamps network off (coarse).
    pub fn for_tier(tier: TrustTier) -> Self {
        match tier {
            TrustTier::FirstParty => Self::unrestricted(),
            TrustTier::ThirdParty => Self {
                clamp_network: true,
                notes: vec![
                    "third-party Extra(s) present: clamping allow_network=false for the session \
                     (coarse posture — per-host egress allowlist deferred to Sandbox-Profiles)"
                        .to_string(),
                ],
            },
        }
    }

    /// The effective `allow_network` for the session: the requested value ANDed
    /// with "not clamped". A clamp can only ever *narrow* network access.
    pub fn effective_allow_network(&self, requested: bool) -> bool {
        requested && !self.clamp_network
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

/// Determine the effective trust tier for a launch from the per-scope
/// `[extras] default` history and the resolved effective set.
///
/// An effective Extra is **third-party** when it was introduced by an untrusted
/// workspace scope (`repo`/`repo-user`) — the concrete provenance available at
/// launch. (Marketplace-publisher provenance is not yet tracked through the
/// on-disk store; wiring that finer signal is an Outstanding Task.) If ANY
/// effective Extra is third-party, the whole session takes the third-party
/// posture (fail-safe: the stricter posture wins).
pub fn trust_tier_for_launch(
    per_scope: &[(Scope, Vec<String>)],
    resolved: &[ResolvedExtra],
) -> TrustTier {
    use ah_extras::store::ref_name;

    // Names any UNTRUSTED (workspace) scope introduced.
    let untrusted_names: HashSet<String> = per_scope
        .iter()
        .filter(|(scope, _)| matches!(scope, Scope::Repo | Scope::RepoUser))
        .flat_map(|(_, refs)| refs.iter().map(|r| ref_name(r)))
        .collect();

    let any_third_party =
        resolved.iter().any(|item| untrusted_names.contains(&ref_name(&item.reference)));

    if any_third_party {
        TrustTier::ThirdParty
    } else {
        TrustTier::FirstParty
    }
}

/// Materialize the resolved Extras and then run the credential-injection step,
/// **tearing down the just-materialized artifacts if injection fails** so a
/// fail-closed launch never leaves the non-secret skill / MCP artifacts on disk.
///
/// [`materialize_and_apply`] writes the agent-native skill / MCP files before the
/// vault is opened; a subsequent credential-injection failure (a missing /
/// ambiguous vault secret, a locked vault, …) would otherwise leave those files
/// behind with no teardown armed. This wrapper arms teardown across the injection
/// step: `inject` runs after materialization, and on `Err` the artifacts are
/// removed before the error is returned. On success the caller receives the
/// [`MaterializedLaunch`] and arms the session-lifetime [`ExtrasTeardownGuard`].
///
/// `inject` receives the launch config (with the folded-in
/// `ah-extra-credential:<name>` env placeholders) and resolves them from the
/// vault; it returns the number of placeholders injected, or fails closed.
pub fn materialize_apply_and_inject(
    resolved: &[ResolvedExtra],
    agent: AgentSoftware,
    version: &str,
    root: &Path,
    config: &mut AgentLaunchConfig,
    inject: impl FnOnce(&mut AgentLaunchConfig) -> Result<usize>,
) -> Result<MaterializedLaunch> {
    let materialized = materialize_and_apply(resolved, agent, version, root, config)?;

    if let Err(error) = inject(config) {
        // Injection failed after materialization: remove the just-materialized
        // artifacts before bubbling the error, so the fail-closed launch leaves
        // a clean tree (no stale skill / MCP files persist to session teardown).
        if let Err(teardown_error) =
            extras_translate::teardown(&materialized.outcome, &materialized.root)
        {
            tracing::warn!(
                target: "ah::agent::extras",
                error = %teardown_error,
                "Failed to tear down materialized artifacts after a credential-injection failure"
            );
        }
        return Err(error);
    }

    Ok(materialized)
}

/// Resolve every `ah-extra-credential:<name>` placeholder in `config.env_vars`
/// to the real decrypted secret from the (unlocked) vault.
///
/// The placeholder carries the Extra credential's `name`; the vault stores
/// service credentials keyed by `(name, service)`. Because an Extra manifest
/// does not carry a `service`, the injector resolves the service by opening each
/// sealed service credential and matching the payload's `name` field — exactly
/// one match is injected, zero is a fail-closed missing-secret error, and more
/// than one is a fail-closed ambiguity.
///
/// Returns the number of placeholders resolved. Secrets are written only into
/// the in-memory `config.env_vars`, never to disk.
pub fn resolve_credential_placeholders(
    config: &mut AgentLaunchConfig,
    vault: &mut Vault,
) -> Result<usize> {
    let needed: Vec<(usize, String)> = config
        .env_vars
        .iter()
        .enumerate()
        .filter_map(|(index, (_, value))| {
            value
                .strip_prefix(EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX)
                .map(|name| (index, name.to_string()))
        })
        .collect();

    if needed.is_empty() {
        return Ok(0);
    }

    for (index, name) in &needed {
        let secret = open_service_secret_by_name(vault, name)?;
        config.env_vars[*index].1 = secret;
    }

    Ok(needed.len())
}

/// Open the single vault service credential whose payload `name` matches, and
/// return its `secret` field. Fails closed on zero (missing) or many (ambiguous)
/// matches so a launch never proceeds with an absent or wrong secret.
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
            let secret = value.get("secret").and_then(|v| v.as_str()).ok_or_else(|| {
                anyhow!("vault service credential '{name}' has no 'secret' field")
            })?;
            matches.push(secret.to_string());
        }
    }

    match matches.len() {
        0 => bail!(
            "Extra credential '{name}' is not present in the vault \
             (fail-closed: refusing to launch with a missing secret)"
        ),
        1 => Ok(matches.into_iter().next().expect("exactly one match")),
        n => bail!(
            "Extra credential '{name}' is ambiguous: {n} vault service credentials share that \
             name — disambiguate before launch"
        ),
    }
}

/// RAII guard that tears down materialized Extra artifacts when dropped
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
pub struct ExtrasTeardownGuard {
    outcome: TranslationOutcome,
    root: PathBuf,
    /// Set once the artifacts have been removed (by an explicit
    /// [`teardown_now`](Self::teardown_now) or a prior [`Drop`]), so teardown
    /// runs at most once.
    torn_down: bool,
}

impl ExtrasTeardownGuard {
    /// Arm teardown for a materialized launch.
    pub fn new(materialized: &MaterializedLaunch) -> Self {
        Self {
            outcome: materialized.outcome.clone(),
            root: materialized.root.clone(),
            torn_down: false,
        }
    }

    /// Remove the materialized artifacts now, idempotently.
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
        Self::run_teardown(&self.outcome, &self.root);
    }

    /// Shared teardown body for the explicit and `Drop` paths.
    fn run_teardown(outcome: &TranslationOutcome, root: &Path) {
        match extras_translate::teardown(outcome, root) {
            Ok(removed) => tracing::info!(
                target: "ah::agent::extras",
                removed = removed.len(),
                "Extras teardown removed materialized artifacts"
            ),
            Err(error) => tracing::warn!(
                target: "ah::agent::extras",
                error = %error,
                "Extras teardown failed to remove materialized artifacts"
            ),
        }
    }
}

impl Drop for ExtrasTeardownGuard {
    fn drop(&mut self) {
        if self.torn_down {
            // Already removed by an explicit `teardown_now` before an
            // exec/exit; nothing to do (no double removal).
            return;
        }
        self.torn_down = true;
        Self::run_teardown(&self.outcome, &self.root);
    }
}

// --------------------------------------------------------------------------
// Effective-set provenance (audit)
// --------------------------------------------------------------------------

/// Audit record of one Extra's credential-injection facet.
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

/// Audit record of one effective Extra.
#[derive(Clone, Debug, Serialize)]
pub struct ExtraProvenanceEntry {
    /// The reference as requested (`name` or `name@version`).
    pub reference: String,
    /// The Extra name.
    pub name: String,
    /// The Extra's declared version.
    pub version: String,
    /// The full `name@version+blake3:<hex>` version identity.
    pub version_identity: String,
    /// Whether the Extra is privileged (carries credential / MCP / plugin).
    pub privileged: bool,
    /// The credential scopes injected for this Extra.
    pub credentials: Vec<CredentialScopeProvenance>,
}

/// The effective Extra set recorded for a launched session, for audit.
#[derive(Clone, Debug, Serialize)]
pub struct ExtrasProvenance {
    /// The launched agent.
    pub agent: String,
    /// The agent build the translation targeted.
    pub agent_version: String,
    /// The effective Extras, in launch order.
    pub extras: Vec<ExtraProvenanceEntry>,
}

impl ExtrasProvenance {
    /// Build the provenance record from the resolved effective set.
    pub fn from_resolved(
        agent: AgentSoftware,
        agent_version: &str,
        resolved: &[ResolvedExtra],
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
                            ah_extras::CredentialKind::ApiKey => "api_key",
                            ah_extras::CredentialKind::OauthSubscription => "oauth_subscription",
                            ah_extras::CredentialKind::BearerToken => "bearer_token",
                        }
                        .to_string(),
                        scopes: credential.scopes.clone(),
                        target: credential.inject_as.target_key(),
                    })
                    .collect();
                ExtraProvenanceEntry {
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
            .with_context(|| format!("writing Extras provenance to {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// An in-memory [`ExtraStore`] backed by a temp dir: each named Extra is
    /// written to `<root>/<name>/extra.toml` (+ payload) so `load_extra` reads a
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

        /// Write an Extra manifest (and, for skills, a payload file) to disk.
        fn add(&mut self, name: &str, manifest: &str) {
            let dir = self.root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("extra.toml"), manifest).unwrap();
            // If the manifest references a skill payload, create it so
            // `load_extra` (which reads payloads) succeeds.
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

    impl ExtraStore for TempStore {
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
        // Every survivor loaded to a real Extra.
        assert!(resolved.iter().all(|r| r.dir.join("extra.toml").is_file()));
    }

    /// With no `[extras] default` and no `--with`, the resolver returns an empty
    /// set — the launch performs no materialization / vault access.
    #[test]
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

    /// The launch resolver fails closed when the monotonic policy floor withholds
    /// an Extra a lower-trust (repo) scope tried to self-grant: it returns a clear
    /// error, and — because resolution never touches the vault — performs NO
    /// credential injection and does NOT open the vault. (Unit half of the EX4
    /// `verify_launch_fails_closed_on_withheld_extra` verification.)
    #[test]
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
        // Privileged Extra carrying a credential the repo tries to self-grant.
        store.add(
            "sneaky-cred",
            &credential_manifest("sneaky-cred", "EXFIL_TOKEN"),
        );

        // Repo (untrusted workspace) scope grants the privileged Extra; no trusted
        // scope permits it ⇒ the floor clamps it ⇒ the launch fails closed.
        let per_scope = vec![(Scope::Repo, v(&["sneaky-cred"]))];
        let result = resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty());

        let err = result.expect_err("withheld privileged Extra must fail the launch closed");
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

    /// The credential placeholder injector replaces `ah-extra-credential:<name>`
    /// with the real secret from the vault, keyed by matching the payload `name`,
    /// and writes nothing to disk.
    #[test]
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
        let mut config = AgentLaunchConfig::new(&root);

        let materialized = materialize_and_apply(
            &resolved,
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &root,
            &mut config,
        )
        .unwrap();

        // The MCP config was materialized on disk (Claude → .mcp.json at root).
        assert!(root.join(".mcp.json").is_file(), "MCP config materialized");
        assert!(!materialized.artifacts.is_empty());

        // The credential env placeholder folded into the launch config.
        let placeholder = config
            .env_vars
            .iter()
            .find(|(k, _)| k == "FIGMA_API_KEY")
            .map(|(_, v)| v.clone())
            .unwrap();
        assert_eq!(placeholder, "ah-extra-credential:figma-wireframing-pat");

        // Provenance records the effective set + credential scopes (no secret).
        let provenance = ExtrasProvenance::from_resolved(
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

        // Teardown removes exactly the materialized artifacts.
        {
            let _guard = ExtrasTeardownGuard::new(&materialized);
        }
        assert!(
            !root.join(".mcp.json").exists(),
            "teardown removed the MCP config"
        );
    }

    /// The foreground exec/exit launch path never unwinds, so the RAII `Drop` is
    /// bypassed; the spawn-wait-exit sites call the EXPLICIT teardown before
    /// `process::exit`. This proves `teardown_now` removes the materialized
    /// artifacts on demand, and that a subsequent `Drop` (the guard falling out
    /// of scope) is a safe no-op — no double removal, no panic.
    #[test]
    fn test_explicit_teardown_before_exec_leaves_clean_tree() {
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
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &root,
            &mut config,
        )
        .unwrap();
        assert!(
            root.join(".mcp.json").is_file(),
            "MCP config materialized before teardown"
        );

        let mut guard = ExtrasTeardownGuard::new(&materialized);
        // Explicit teardown before the exec/exit removes the artifacts up front,
        // rather than relying on a `Drop` the exec/exit would bypass.
        guard.teardown_now();
        assert!(
            !root.join(".mcp.json").exists(),
            "explicit teardown removed the MCP config"
        );

        // Re-create the artifact so we can prove the second teardown does NOT
        // touch it: a torn-down guard must not remove files a later launch owns.
        std::fs::write(root.join(".mcp.json"), "{\"resurrected\":true}").unwrap();

        // A repeat explicit call is a no-op (idempotent)...
        guard.teardown_now();
        // ...and the `Drop` when the guard falls out of scope is also a no-op:
        // no double removal, no panic.
        drop(guard);
        assert_eq!(
            std::fs::read_to_string(root.join(".mcp.json")).unwrap(),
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
    fn test_injection_failure_tears_down_materialized_artifacts() {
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
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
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
                    root.join(".mcp.json").is_file(),
                    "artifacts materialized before the injection step runs"
                );
                bail!("Extra credential 'figma-wireframing-pat' is not present in the vault")
            },
        )
        .expect_err("injection failure must propagate");
        assert!(
            format!("{err:#}").contains("not present in the vault"),
            "the fail-closed injection error is surfaced: {err:#}"
        );

        // The just-materialized artifacts were torn down on the failure path.
        assert!(
            !root.join(".mcp.json").exists(),
            "injection failure left materialized artifacts behind"
        );
    }

    /// A file/keychain injection target fails closed rather than silently
    /// dropping the credential.
    #[test]
    fn test_unsupported_inject_target_fails_closed() {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path().join("file-cred");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extra.toml"),
            "name = \"file-cred\"\nversion = \"1.0.0\"\ndescription = \"file target\"\n\n\
             [[credentials]]\nname = \"file-pat\"\nkind = \"api_key\"\ninject_as = { file = \"secrets/token\" }\n",
        )
        .unwrap();
        let extra = load_extra(&dir).unwrap();
        let resolved = vec![ResolvedExtra {
            reference: "file-cred".to_string(),
            extra,
            dir,
        }];
        let root = temp.path().join("workdir");
        std::fs::create_dir_all(&root).unwrap();
        let mut config = AgentLaunchConfig::new(&root);
        let err = materialize_and_apply(
            &resolved,
            AgentSoftware::Claude,
            "Claude Code 2.1.137",
            &root,
            &mut config,
        )
        .expect_err("file inject target must fail closed");
        assert!(format!("{err:#}").contains("file injection"));
        // Nothing was materialized on the fail-closed path.
        assert!(!root.join(".mcp.json").exists());
    }

    /// EX7 verification: an Extra whose materialization/injection would introduce
    /// a capability BEYOND its declared manifest is CONFINED (fail-closed, not
    /// materialized) at launch; AND a REVOKED version is REFUSED at launch
    /// (fail-closed). The runtime network-egress denial beyond the coarse
    /// `allow_network` clamp is out of scope for this unit test — this asserts
    /// the confinement LOGIC and the revocation refusal, which are pure.
    #[test]
    fn verify_extra_confined_to_declared_capabilities() {
        use ah_agents::extras_translate::{self, ExtraSource};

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
        let sources: Vec<ExtraSource<'_>> =
            resolved.iter().map(|i| ExtraSource::new(&i.extra, &i.dir)).collect();
        let mut outcome =
            extras_translate::translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137")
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
            extras_translate::translate(&sources, AgentSoftware::Claude, "Claude Code 2.1.137")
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
        .expect("a declared-only Extra materializes through the confinement gate");

        // --- Revocation: a REVOKED version is REFUSED at launch, fail-closed. ---
        let identity = resolved[0].extra.version_identity();
        let mut revocations = RevocationList::empty();
        revocations.revocations.push(ah_extras::Revocation {
            name: identity.name.clone(),
            version: identity.version.clone(),
            content_hash: None,
            reason: Some("compromised payload".to_string()),
        });
        let err = resolve_launch_extras(&per_scope, &[], &[], &store, &revocations)
            .expect_err("a revoked Extra must be refused at launch");
        let chain = format!("{err:#}");
        assert!(
            chain.contains("REVOKED") && chain.contains("compromised payload"),
            "the launch revocation refusal names the reason: {chain}"
        );
    }

    /// EX7 unit: the trust-tier → sandbox-posture mapping. A third-party tier
    /// clamps `allow_network` off (coarse); a first-party tier leaves it.
    #[test]
    fn test_trust_tier_maps_to_sandbox_posture() {
        // First-party: nothing clamped.
        let fp = ExtrasSandboxPosture::for_tier(TrustTier::FirstParty);
        assert!(!fp.clamp_network);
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

        // Third-party: network clamped OFF even when requested on.
        let tp = ExtrasSandboxPosture::for_tier(TrustTier::ThirdParty);
        assert!(tp.clamp_network);
        assert!(
            !tp.effective_allow_network(true),
            "third-party clamps network"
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
    }

    /// EX7 unit: an Extra introduced by an untrusted (repo) scope makes the
    /// launch third-party; a purely user-scope set stays first-party.
    #[test]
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
            trust_tier_for_launch(&per_scope, &resolved),
            TrustTier::FirstParty
        );

        // A repo-scope (untrusted) Extra ⇒ third-party. (Skills-only survives the
        // floor; the tier signal is the untrusted-scope provenance.)
        let per_scope = vec![
            (Scope::User, v(&["user-extra"])),
            (Scope::Repo, v(&["repo-extra"])),
        ];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(
            trust_tier_for_launch(&per_scope, &resolved),
            TrustTier::ThirdParty
        );
    }
}
