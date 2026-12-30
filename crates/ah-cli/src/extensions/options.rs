// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extensions options <NAME>` — the CLI surface of the EX13 schema-driven
//! options editor + the launch-options override view.
//!
//! - **`--set KEY=VALUE [--scope org|team|workspace|repo]`** edits the stored
//!   per-extra options, writing the `extensions.<name>.options.<key>` keys into the
//!   EX11 `extensions` named fragment (CFG3 `config_fragments`) at the chosen scope,
//!   via the same read-modify-write projection the WebUI settings dialog uses.
//!   Each value is validated against the Extension's `[[options]]` schema (EX10)
//!   before it is stored.
//! - **No `--set`** prints the RESOLVED effective option map for the Extension: the
//!   stored scope options merged across scopes, the declared defaults filled in,
//!   and the per-task `--with <name>:key=value` overrides layered ON TOP for a
//!   one-task view (EX12 override layering). With `--resolve`, a `secret-ref`
//!   option is resolved through the vault to its credential value; without it,
//!   only the (non-secret) vault credential *reference* is shown.
//!
//! A `secret-ref` option NEVER stores a plaintext secret: the stored value is
//! the vault credential reference, and the secret is materialized only in memory
//! by resolving it through the vault — never written to the config or the
//! database.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use serde_json::{Value as J, json};

use ah_extensions::store::ExtensionStore as _;
use ah_extensions::{ExtensionManifest, OptionType, load_extension, parse_with_selector};
use ah_local_db::config_fragments::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use ah_local_db::{DEFAULT_TENANT_ID, Database};

use crate::config::ConfigResult;

/// The scope an `ah extensions options --set` edit lands in (the EX11 database
/// fragment tiers). Mirrors the WebUI/TUI scope picker.
#[derive(Debug, Clone, Copy, ValueEnum, Default, PartialEq, Eq)]
pub enum OptionsScopeArg {
    /// Org-wide (the broadest database tier) — the default.
    #[default]
    Org,
    /// Team values.
    Team,
    /// Workspace values.
    Workspace,
    /// Repository values (held in the database rather than in-tree).
    Repo,
}

impl OptionsScopeArg {
    fn fragment_scope(self) -> FragmentScope {
        match self {
            OptionsScopeArg::Org => FragmentScope::Org,
            OptionsScopeArg::Team => FragmentScope::Team,
            OptionsScopeArg::Workspace => FragmentScope::Workspace,
            OptionsScopeArg::Repo => FragmentScope::Repo,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            OptionsScopeArg::Org => "org",
            OptionsScopeArg::Team => "team",
            OptionsScopeArg::Workspace => "workspace",
            OptionsScopeArg::Repo => "repo",
        }
    }

    /// Every scope in ascending precedence order (org < team < workspace < repo),
    /// for assembling the resolved read view.
    fn ascending() -> [OptionsScopeArg; 4] {
        [
            OptionsScopeArg::Org,
            OptionsScopeArg::Team,
            OptionsScopeArg::Workspace,
            OptionsScopeArg::Repo,
        ]
    }
}

#[derive(Debug, Clone, Args)]
pub struct OptionsArgs {
    /// The Extension whose options to edit / show (as stored under
    /// `$AH_HOME/extras/<name>`).
    pub name: String,

    /// Set one stored option: `KEY=VALUE`. Repeatable. Validated against the
    /// Extension's `[[options]]` schema. For a `secret-ref` option, `VALUE` is the
    /// vault credential reference (never a plaintext secret).
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub set: Vec<String>,

    /// The scope the `--set` edits land in (default: org).
    #[arg(long, value_enum, default_value_t = OptionsScopeArg::Org)]
    pub scope: OptionsScopeArg,

    /// A per-task option override for the resolve view:
    /// `<name>[:key=value[,key=value…]]`. Repeatable. Layers OVER the stored
    /// scope options for a one-task view (the launch-options override).
    #[arg(long = "with", value_name = "SELECTOR")]
    pub with: Vec<String>,

    /// Resolve `secret-ref` options through the vault to their credential value
    /// (opens + unlocks the local vault). Without it, only the credential
    /// reference is shown.
    #[arg(long)]
    pub resolve: bool,

    /// Vault passphrase for `--resolve` (falls back to `AH_VAULT_PASSPHRASE` /
    /// prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
}

impl OptionsArgs {
    /// Execute `ah extensions options`.
    pub async fn run(self, config: &ConfigResult, json_output: bool) -> Result<()> {
        // Load the Extension manifest for the `[[options]]` schema (EX10) that drives
        // validation and default-filling. Built-in Extensions resolve beneath
        // the installed ones ("installed by default").
        let store = crate::extensions_resolve::resolution_store(config);
        let dir = store.extension_dir(&self.name).ok_or_else(|| {
            anyhow::anyhow!(
                "Extension '{}' is not installed in the local store; add it with \
                 `ah extensions add {} --from <path>`",
                self.name,
                self.name
            )
        })?;
        let extra = load_extension(&dir)
            .with_context(|| format!("loading Extension '{}' manifest", self.name))?;
        let manifest = &extra.manifest;

        if self.set.is_empty() {
            self.show_resolved(manifest, json_output).await
        } else {
            self.apply_sets(manifest, json_output).await
        }
    }

    /// `--set KEY=VALUE …`: validate + persist the stored options at the chosen
    /// scope via the EX11 `extensions` fragment.
    async fn apply_sets(&self, manifest: &ExtensionManifest, json_output: bool) -> Result<()> {
        // Parse + validate every `KEY=VALUE` against the schema BEFORE any write,
        // so a bad value never lands a partial edit.
        let mut writes: Vec<(String, String)> = Vec::new();
        for entry in &self.set {
            let (key, value) = entry
                .split_once('=')
                .ok_or_else(|| anyhow::anyhow!("invalid --set '{entry}': expected KEY=VALUE"))?;
            let key = key.trim();
            let value = value.trim();
            manifest.validate_option_value(key, value).map_err(|e| anyhow::anyhow!("{e}"))?;
            writes.push((key.to_string(), value.to_string()));
        }

        // Read-modify-write the `extensions` fragment at the chosen scope so every
        // other key (enablement, other options) is preserved.
        // The daemon database: the one every launch's database layers read
        // (the REST server's, and `ah agent start`'s through
        // `workspace_db_layer`). `state.db` (`Database::open_default`) is the
        // CLI's own store, which no launch reads options from.
        let db = Database::open_daemon_default().await.context("open the daemon database")?;
        let store = ConfigFragmentsStore::new(db.pool());
        let scope = self.scope.fragment_scope();
        let existing = store
            .get_fragment(
                DEFAULT_TENANT_ID,
                scope,
                "",
                ah_extensions::fragment::FRAGMENT_NAME,
            )
            .await
            .context("read existing extras fragment")?;
        let (mut document, enforced) = existing
            .map(|f| (f.document, f.enforced))
            .unwrap_or_else(|| (json!({ "extensions": {} }), Vec::new()));

        for (key, value) in &writes {
            set_option_in_document(&mut document, &self.name, key, value);
        }

        store
            .upsert_fragment(
                DEFAULT_TENANT_ID,
                &NewConfigFragment {
                    scope,
                    scope_key: String::new(),
                    fragment_name: ah_extensions::fragment::FRAGMENT_NAME.to_string(),
                    document,
                    enforced,
                    updated_by: None,
                },
            )
            .await
            .context("persist extras fragment")?;

        if json_output {
            let set: serde_json::Map<String, J> =
                writes.iter().map(|(k, v)| (k.clone(), J::String(v.clone()))).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "extra": self.name,
                    "scope": self.scope.as_str(),
                    "set": set,
                }))?
            );
        } else {
            for (key, value) in &writes {
                let shown = if manifest.option_is_secret_ref(key) {
                    format!("{value} (secret-ref → vault credential)")
                } else {
                    value.clone()
                };
                println!(
                    "Set extensions.{}.options.{} = {} at the {} scope.",
                    self.name,
                    key,
                    shown,
                    self.scope.as_str()
                );
            }
        }
        Ok(())
    }

    /// With no `--set`, print the resolved effective option map. The map combines
    /// stored scope options, declared defaults, and per-task `--with` overrides;
    /// `secret-ref` options resolve through the vault when `--resolve` is set.
    async fn show_resolved(&self, manifest: &ExtensionManifest, json_output: bool) -> Result<()> {
        // 1. Assemble the stored options across scopes (org < team < workspace <
        //    repo precedence), tracking which scope each value won from.
        // The daemon database: the one every launch's database layers read
        // (the REST server's, and `ah agent start`'s through
        // `workspace_db_layer`). `state.db` (`Database::open_default`) is the
        // CLI's own store, which no launch reads options from.
        let db = Database::open_daemon_default().await.context("open the daemon database")?;
        let store = ConfigFragmentsStore::new(db.pool());
        let mut stored: BTreeMap<String, (String, String)> = BTreeMap::new(); // key -> (value, scope)
        for scope in OptionsScopeArg::ascending() {
            if let Some(frag) = store
                .get_fragment(
                    DEFAULT_TENANT_ID,
                    scope.fragment_scope(),
                    "",
                    ah_extensions::fragment::FRAGMENT_NAME,
                )
                .await
                .context("read extras fragment")?
            {
                if let Some(options) = frag
                    .document
                    .get("extensions")
                    .and_then(|e| e.get(&self.name))
                    .and_then(|n| n.get("options"))
                    .and_then(|o| o.as_object())
                {
                    for (key, value) in options {
                        if let Some(value) = json_scalar_to_string(value) {
                            stored.insert(key.clone(), (value, scope.as_str().to_string()));
                        }
                    }
                }
            }
        }

        // 2. Parse the per-task `--with` overrides for THIS Extension (the
        //    launch-options view). A selector naming a different Extension is ignored.
        let mut per_task: BTreeMap<String, String> = BTreeMap::new();
        for selector in &self.with {
            let parsed = parse_with_selector(selector).map_err(|e| anyhow::anyhow!("{e}"))?;
            if parsed.name() != self.name {
                continue;
            }
            for (key, value) in parsed.options {
                manifest
                    .validate_option_value(&key, &value)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                per_task.insert(key, value);
            }
        }

        // 3. Build the effective map per declared option: per-task override wins,
        //    else the stored scope value, else the declared default.
        let mut vault = if self.resolve {
            Some(self.open_vault()?)
        } else {
            None
        };

        let mut out = serde_json::Map::new();
        for opt in &manifest.options {
            let key = opt.key.as_str();
            let (raw_value, source) = if let Some(value) = per_task.get(key) {
                (Some(value.clone()), "per-task".to_string())
            } else if let Some((value, scope)) = stored.get(key) {
                (Some(value.clone()), scope.clone())
            } else if let Some(default) = &opt.default {
                (
                    Some(default.as_interpolation_string()),
                    "default".to_string(),
                )
            } else {
                (None, "unset".to_string())
            };

            if raw_value.is_none() && opt.required {
                bail!(
                    "extra '{}': required option '{}' has no value and no default",
                    self.name,
                    key
                );
            }

            let mut entry = serde_json::Map::new();
            entry.insert(
                "type".to_string(),
                J::String(opt.option_type.token().to_string()),
            );
            entry.insert("source".to_string(), J::String(source));
            if opt.option_type == OptionType::SecretRef {
                entry.insert("secretRef".to_string(), J::Bool(true));
                if let Some(reference) = &raw_value {
                    entry.insert("reference".to_string(), J::String(reference.clone()));
                    if let Some(vault) = vault.as_mut() {
                        let secret =
                            open_service_secret_by_name(vault, reference).with_context(|| {
                                format!("resolving secret-ref option '{key}' → '{reference}'")
                            })?;
                        entry.insert("resolved".to_string(), J::Bool(true));
                        entry.insert("value".to_string(), J::String(secret));
                    } else {
                        entry.insert("resolved".to_string(), J::Bool(false));
                    }
                }
            } else if let Some(value) = &raw_value {
                entry.insert("value".to_string(), J::String(value.clone()));
            }
            out.insert(key.to_string(), J::Object(entry));
        }

        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "extra": self.name,
                    "options": J::Object(out),
                }))?
            );
        } else {
            println!("Options for Extension '{}':", self.name);
            for (key, entry) in &out {
                let ty = entry.get("type").and_then(J::as_str).unwrap_or("");
                let source = entry.get("source").and_then(J::as_str).unwrap_or("");
                let shown = if entry.get("secretRef").and_then(J::as_bool) == Some(true) {
                    match entry.get("value").and_then(J::as_str) {
                        Some(_) => "<resolved from vault>".to_string(),
                        None => entry
                            .get("reference")
                            .and_then(J::as_str)
                            .map(|r| format!("{r} (vault credential, unresolved)"))
                            .unwrap_or_else(|| "(unset)".to_string()),
                    }
                } else {
                    entry.get("value").and_then(J::as_str).unwrap_or("(unset)").to_string()
                };
                println!("  {key} ({ty}) = {shown} [from {source}]");
            }
        }
        Ok(())
    }

    /// Open + unlock the local vault for `secret-ref` resolution.
    fn open_vault(&self) -> Result<ah_vault::Vault> {
        let credentials_dir = ah_credentials::CredentialsConfig::default()
            .storage_dir()
            .map_err(|e| anyhow::anyhow!("resolve credentials storage dir: {e}"))?;
        let mut vault = ah_vault::Vault::open(&credentials_dir);
        if !vault.is_initialized() {
            bail!(
                "no vault on this device (run `ah login` first); resolving a secret-ref option \
                 requires an enrolled vault"
            );
        }
        crate::credentials::vault_unlock::unlock_vault(&mut vault, self.vault_passphrase.clone())
            .context("unlock vault")?;
        Ok(vault)
    }
}

/// Set `extensions.<name>.options.<key> = value` inside an `extras`-rooted fragment
/// document, creating intermediate objects and leaving every other key
/// untouched (the EX11 write projection, mirroring the server's
/// `set_enabled_in_document`).
fn set_option_in_document(document: &mut J, name: &str, key: &str, value: &str) {
    let root = document.as_object_mut().expect("extras fragment document is an object");
    root.entry("extensions".to_string())
        .or_insert_with(|| J::Object(Default::default()))
        .as_object_mut()
        .expect("extras subtree is an object")
        .entry(name.to_string())
        .or_insert_with(|| J::Object(Default::default()))
        .as_object_mut()
        .expect("per-extra entry is an object")
        .entry("options".to_string())
        .or_insert_with(|| J::Object(Default::default()))
        .as_object_mut()
        .expect("options subtree is an object")
        .insert(key.to_string(), J::String(value.to_string()));
}

/// Render a stored option JSON scalar (`string`/`bool`/`int`) as its string
/// form, matching `${options.<key>}` interpolation.
fn json_scalar_to_string(value: &J) -> Option<String> {
    match value {
        J::String(s) => Some(s.clone()),
        J::Bool(b) => Some(b.to_string()),
        J::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Open the single vault service credential whose payload `name` matches, and
/// return its `secret` field. Fails closed on zero (missing) or many
/// (ambiguous) matches. Mirrors the launch-time injector
/// (`agent::extensions_launch::open_service_secret_by_name`) so a `secret-ref`
/// option resolves exactly like a `[[credentials]]` env injection.
fn open_service_secret_by_name(vault: &mut ah_vault::Vault, name: &str) -> Result<String> {
    let ids = vault
        .service_credential_ids()
        .map_err(|e| anyhow::anyhow!("listing vault service credentials: {e}"))?;
    let mut matches: Vec<String> = Vec::new();
    for id in ids {
        let bytes = vault
            .open_object(&id)
            .map_err(|e| anyhow::anyhow!("opening vault object '{id}': {e}"))?;
        let value: J = serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("parsing vault service credential '{id}': {e}"))?;
        if value.get("name").and_then(J::as_str) == Some(name) {
            if !ah_vault::service_payload_belongs_to(&value, &id) {
                return Err(ah_vault::VaultError::ServiceCredentialMismatch(id).into());
            }
            let secret = value.get("secret").and_then(J::as_str).ok_or_else(|| {
                anyhow::anyhow!("vault service credential '{name}' has no 'secret' field")
            })?;
            matches.push(secret.to_string());
        }
    }
    match matches.len() {
        0 => bail!(
            "secret-ref credential '{name}' is not present in the vault \
             (fail-closed: refusing to resolve a missing secret)"
        ),
        1 => Ok(matches.into_iter().next().expect("exactly one match")),
        n => bail!("secret-ref credential '{name}' is ambiguous: {n} vault credentials share it"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `secret-ref` option gets a credential only from the vault object of that credential's id. The error
    /// names the id only.
    #[test]
    fn a_secret_ref_resolves_only_to_the_credential_it_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut vault = ah_vault::Vault::open(dir.path().join("vault"));
        vault.create("secret-ref-passphrase").expect("create the vault");
        let payload = json!({
            "name": "wanted", "service": "svc", "kind": "api_key", "secret": "FAKE-SECRET-VALUE",
        })
        .to_string();
        vault
            .seal_service_credential("wanted", "svc", payload.as_bytes())
            .expect("seal");
        let secret =
            open_service_secret_by_name(&mut vault, "wanted").expect("control: it resolves");
        assert_eq!(secret, "FAKE-SECRET-VALUE");

        vault.remove_service_credential("wanted", "svc").expect("remove");
        vault
            .seal_service_credential("elsewhere", "svc", payload.as_bytes())
            .expect("seal under another id");
        let error = open_service_secret_by_name(&mut vault, "wanted").expect_err("refused");
        let text = format!("{error:#}");
        let id = ah_vault::svc_object_id("elsewhere", "svc");
        assert!(
            text.contains(&id) && text.contains("ah credentials add"),
            "{text}"
        );
        assert!(!text.contains("FAKE-SECRET-VALUE"), "{text}");
    }
}
