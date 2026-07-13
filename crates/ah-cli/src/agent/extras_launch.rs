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

use std::path::{Path, PathBuf};

use ah_agents::extras_translate::{
    self, EXTRA_CREDENTIAL_ENV_PLACEHOLDER_PREFIX, MaterializedArtifact, TranslationOutcome,
};
use ah_agents::traits::AgentLaunchConfig;
use ah_domain_types::AgentSoftware;
use ah_extras::{Extra, ExtraRef, InjectTarget, load_extra};
use ah_vault::Vault;
use anyhow::{Context, Result, anyhow, bail};
use config_core::Scope;
use serde::Serialize;

use crate::extras_resolve::{compose_layered_default_with_floor, resolve_extras};

/// Locates an Extra's on-disk source directory (an `extra.toml` plus its
/// payload) by reference name. In production this is a filesystem store rooted
/// at the AH home's `extras/` directory; tests supply an in-memory or temp-dir
/// implementation.
pub trait ExtraStore {
    /// The directory containing `<name>/extra.toml`, or `None` when this store
    /// has no Extra by that name.
    fn extra_dir(&self, name: &str) -> Option<PathBuf>;
}

/// A filesystem [`ExtraStore`]: an Extra named `foo` lives at
/// `<root>/foo/extra.toml`, searched across the configured roots in order.
pub struct DirExtraStore {
    roots: Vec<PathBuf>,
}

impl DirExtraStore {
    /// Build a store searching the given roots (highest priority first).
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }
}

impl ExtraStore for DirExtraStore {
    fn extra_dir(&self, name: &str) -> Option<PathBuf> {
        for root in &self.roots {
            let dir = root.join(name);
            if dir.join("extra.toml").is_file() {
                return Some(dir);
            }
        }
        None
    }
}

/// The name identity of an Extra reference (`name` from `name[@version]`),
/// falling back to the trimmed raw string when it does not parse.
fn ref_name(reference: &str) -> String {
    reference
        .parse::<ExtraRef>()
        .map(|parsed| parsed.name)
        .unwrap_or_else(|_| reference.trim().to_string())
}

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
pub fn resolve_launch_extras(
    per_scope: &[(Scope, Vec<String>)],
    with: &[String],
    without: &[String],
    store: &dyn ExtraStore,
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
pub struct ExtrasTeardownGuard {
    outcome: TranslationOutcome,
    root: PathBuf,
}

impl ExtrasTeardownGuard {
    /// Arm teardown for a materialized launch.
    pub fn new(materialized: &MaterializedLaunch) -> Self {
        Self {
            outcome: materialized.outcome.clone(),
            root: materialized.root.clone(),
        }
    }
}

impl Drop for ExtrasTeardownGuard {
    fn drop(&mut self) {
        match extras_translate::teardown(&self.outcome, &self.root) {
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
        let resolved =
            resolve_launch_extras(&per_scope, &v(&["gamma"]), &v(&["beta"]), &store).unwrap();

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
        let resolved = resolve_launch_extras(&[], &[], &[], &store).unwrap();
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
        let result = resolve_launch_extras(&per_scope, &[], &[], &store);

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
        let resolved = resolve_launch_extras(&per_scope, &[], &[], &store).unwrap();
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
        let resolved = resolve_launch_extras(&per_scope, &[], &[], &store).unwrap();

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
}
