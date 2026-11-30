// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extensions enable|disable <NAME> [--scope] [--clear]` — write or clear
//! one scope's `extensions.<NAME>.enabled` key and nothing else
//! (`specs/CLI/extensions.md` §"Planned Changes: Enabled Practices";
//! Enabled-Practices EP1).
//!
//! Unlike `add` and `remove`, these commands install, verify and purge
//! nothing, never touch the `[extensions] default` list, and never touch the
//! admin disabled state. Before writing they refuse:
//!
//! - `enable` of an Extension that is neither installed nor built in;
//! - a name the `[extensions]` section reserves (`default`, `trust`);
//! - a key a more foundational layer **pins** — on the key itself, on its
//!   `[extensions.<NAME>]` table or on `[extensions]` — since a pin masks the
//!   key out of every layer above it, so a value written (or cleared) at the
//!   target scope could never take effect. The refusal is the one every
//!   configuration writer reports (`Provenance::refuse_pinned_write`,
//!   `specs/Configuration.md` §"Admin-enforced values"), naming the key, the
//!   target scope, the pinning scope and the pinned path;
//! - a write that would make the final enablement-resolution step fail (two
//!   providers of an exclusive slot, a provider missing a contract option, a
//!   missing `depends_on` Extension, an effective `conflicts` Extension),
//!   naming every involved key's origin. A failure the configuration already
//!   had before the write is not the write's doing and does not refuse it, so
//!   the commands can be used to repair a broken configuration one key at a
//!   time.
//!
//! A refused command leaves the scope file byte-for-byte unchanged: the
//! post-write resolution is computed in memory from the current resolution's
//! provenance, and the file is written only after every check passes, through
//! the compare-and-swap configuration writer.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use anyhow::{Context, Result};
use clap::Args;
use config_core::Scope;
use serde_json::{Value as J, json};

use ah_extensions::enablement::{FinalStepFailures, check_final_step, describe_enablement_origin};
use ah_extensions::fragment;
use ah_extensions::manage::ExtensionsScope;
use ah_extensions::store::ExtensionStore;

use crate::config::ConfigResult;
use crate::extensions_resolve::{configured_effective_names, resolution_store, scope_describer};

use super::commands::ScopeArg;

/// Arguments shared by `ah extensions enable` and `ah extensions disable`.
#[derive(Debug, Clone, Args)]
pub struct EnablementArgs {
    /// The Extension whose enablement key to write.
    pub name: String,
    /// The configuration scope to write (default: user).
    #[arg(long, value_enum, default_value_t = ScopeArg::User)]
    pub scope: ScopeArg,
    /// Remove the key at the scope instead of writing it, so the value is
    /// inherited from lower-precedence scopes or the built-in default.
    #[arg(long)]
    pub clear: bool,
}

/// Why `ah extensions enable|disable` refused, as a typed error so callers and
/// tests can tell the refusals apart.
#[derive(Debug)]
pub enum EnablementRefusal {
    /// `enable` of an Extension that is neither installed nor built in.
    NotInstalled(String),
    /// A name reserved by the `[extensions]` section, or not one key segment.
    InvalidName(String),
    /// The write would make the final enablement-resolution step fail.
    WouldNotResolve(FinalStepFailures),
}

impl std::fmt::Display for EnablementRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnablementRefusal::NotInstalled(name) => write!(
                f,
                "Extension '{name}' is not installed and is not a built-in; install it with \
                 `ah extensions add {name} --from <path>` or `ah extensions install {name}`"
            ),
            EnablementRefusal::InvalidName(message) => f.write_str(message),
            EnablementRefusal::WouldNotResolve(failures) => write!(
                f,
                "refusing the write: Extension enablement would not resolve after it: \
                 {failures}"
            ),
        }
    }
}

impl std::error::Error for EnablementRefusal {}

/// The outcome of an accepted write, for rendering.
struct Written {
    key: String,
    scope: ExtensionsScope,
    path: std::path::PathBuf,
    value: Option<bool>,
    effective: Option<bool>,
    effective_origin: String,
    /// What the write did to the profiles' site modes, for an Extension that
    /// declares site packs (`crate::browser_site_pack::sync_extension_pack_rules`).
    site_pack_rules: Vec<crate::browser_site_pack::PackRulesChange>,
}

impl EnablementArgs {
    /// Execute `enable` (`enabled = true`) or `disable` (`enabled = false`).
    pub fn run(&self, config: &ConfigResult, enabled: bool, json_output: bool) -> Result<()> {
        let written = self.apply(config, enabled)?;
        let verb = match (written.value, enabled) {
            (None, _) => "Cleared",
            (Some(_), true) => "Enabled",
            (Some(_), false) => "Disabled",
        };
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "extension": self.name,
                    "key": written.key,
                    "scope": written.scope.as_str(),
                    "path": written.path.display().to_string(),
                    "value": written.value,
                    "cleared": written.value.is_none(),
                    "effective": written.effective,
                    "effectiveOrigin": written.effective_origin,
                    "sitePackRules": written
                        .site_pack_rules
                        .iter()
                        .map(crate::browser_site_pack::PackRulesChange::to_json)
                        .collect::<Vec<_>>(),
                }))?
            );
        } else {
            match written.value {
                Some(value) => println!(
                    "{verb} '{}': {} = {value} at the {} scope ({}).",
                    self.name,
                    written.key,
                    written.scope.as_str(),
                    written.path.display()
                ),
                None => println!(
                    "{verb} {} at the {} scope ({}).",
                    written.key,
                    written.scope.as_str(),
                    written.path.display()
                ),
            }
            println!(
                "  effective: {} ({})",
                written
                    .effective
                    .map(|b| if b { "enabled" } else { "disabled" })
                    .unwrap_or("not enabled"),
                written.effective_origin
            );
            for change in &written.site_pack_rules {
                for (site, mode) in &change.added {
                    println!(
                        "  profile {}: {site} set {} ({})",
                        change.profile,
                        mode.as_str(),
                        change.source
                    );
                }
                for (site, by) in &change.covered {
                    println!(
                        "  profile {}: {site} kept as the rule for {by} sets it",
                        change.profile
                    );
                }
                for site in &change.removed {
                    println!(
                        "  profile {}: removed the rule for {site} ({})",
                        change.profile, change.source
                    );
                }
            }
        }
        for change in &written.site_pack_rules {
            if let Some(error) = &change.error {
                eprintln!(
                    "warning: profile {} was not updated for {}: {error}",
                    change.profile, change.source
                );
            }
        }
        if written.site_pack_rules.iter().any(|change| change.error.is_some()) {
            anyhow::bail!(
                "'{}' was {} but some browser profiles could not be updated (above)",
                self.name,
                if enabled { "enabled" } else { "disabled" }
            );
        }
        Ok(())
    }

    /// Check, then write. Every refusal happens before the file is touched.
    fn apply(&self, config: &ConfigResult, enabled: bool) -> Result<Written> {
        let name = self.name.as_str();
        if ah_config_types::extensions::is_reserved_extension_name(name) {
            return Err(EnablementRefusal::InvalidName(format!(
                "'{name}' is a reserved [extensions] key, not an Extension name (reserved: {})",
                ah_config_types::extensions::RESERVED_EXTENSION_NAMES.join(", ")
            ))
            .into());
        }
        if name.is_empty() || name.contains('.') {
            return Err(EnablementRefusal::InvalidName(format!(
                "'{name}' is not an Extension name: it must be one non-empty configuration key \
                 segment (no '.')"
            ))
            .into());
        }

        let store = resolution_store(config);
        if enabled && !self.clear && store.extension_dir(name).is_none() {
            return Err(EnablementRefusal::NotInstalled(name.to_string()).into());
        }

        let scope: ExtensionsScope = self.scope.into();
        let target_scope = scope.config_scope();
        let path = scope.config_path(&config.paths)?;
        let key = fragment::enabled_key(name);
        let describe = scope_describer(config);

        // A pin set by a layer below the target on the key, on a table
        // containing it or on a key inside it masks the key out of the target,
        // so the write (or the clear) could never take effect: refused by the
        // rule every configuration writer shares, as a value-free
        // `PinnedWrite`. A pin at or above the target leaves its value
        // writable.
        config.provenance.refuse_pinned_write(
            if self.clear { "delete" } else { "set" },
            &key,
            target_scope,
        )?;

        // The resolution after the write, computed in memory, against the one
        // before it: only a failure the write introduces refuses it.
        let new_value = (!self.clear).then_some(enabled);
        let (merged, provenance) =
            simulate_enabled_write(config, &key, target_scope, new_value.map(J::Bool));
        let manifest_of = |n: &str| -> Option<ah_extensions::ExtensionManifest> {
            let dir = store.extension_dir(n)?;
            ah_extensions::load_extension(&dir).ok().map(|extra| extra.manifest)
        };
        let before: std::collections::BTreeSet<String> = check_final_step(
            &configured_effective_names(&config.resolved_json, &config.provenance, &store),
            manifest_of,
            |_| String::new(),
        )
        .err()
        .map(|failures| failures.0.iter().map(|f| f.subject()).collect())
        .unwrap_or_default();
        if let Err(failures) = check_final_step(
            &configured_effective_names(&merged, &provenance, &store),
            manifest_of,
            |n| describe_enablement_origin(n, &provenance, &[], &[], &describe),
        ) {
            let introduced: Vec<_> = failures
                .0
                .into_iter()
                .filter(|failure| !before.contains(&failure.subject()))
                .collect();
            if !introduced.is_empty() {
                return Err(
                    EnablementRefusal::WouldNotResolve(FinalStepFailures(introduced)).into(),
                );
            }
        }

        // Every check passed: write (or clear) the one key.
        let options = config_core::writer::CasOptions::default();
        match new_value {
            Some(value) => {
                config_core::writer::write_config_key_cas(
                    &path,
                    &key,
                    toml::Value::Boolean(value),
                    &options,
                )
                .with_context(|| format!("write {key} to {}", path.display()))?;
            }
            None => {
                if path.exists() {
                    clear_enabled_key(&path, &key, name, &options)
                        .with_context(|| format!("clear {key} in {}", path.display()))?;
                }
            }
        }

        let effective = merged.pointer(&format!("/extensions/{name}/enabled")).and_then(J::as_bool);

        // SITE-AREQ4: enabling an Extension that declares site packs writes
        // each pack's default mode into every profile (for the domains no
        // rule covers); making it not effective removes those rules.
        let site_pack_rules = match manifest_of(name) {
            Some(manifest) if !manifest.site_packs.is_empty() => {
                let now_effective = configured_effective_names(&merged, &provenance, &store)
                    .iter()
                    .any(|n| n == name);
                crate::browser_site_pack::sync_extension_pack_rules(&manifest, now_effective)?
            }
            _ => Vec::new(),
        };
        Ok(Written {
            key,
            scope,
            path,
            value: new_value,
            effective,
            effective_origin: describe_enablement_origin(name, &provenance, &[], &[], &describe),
            site_pack_rules,
        })
    }
}

/// Remove `key` (`extensions.<name>.enabled`) from the file at `path` through
/// the compare-and-swap writer, as a format-preserving patch: every comment and
/// other key survive, and so does a concurrent edit of the file.
fn clear_enabled_key(
    path: &std::path::Path,
    key: &str,
    name: &str,
    options: &config_core::writer::CasOptions,
) -> Result<()> {
    let edit = |document: &mut config_core::writer::toml_edit::Document| -> Result<()> {
        config_core::writer::remove_dotted_item(document, key)?;
        prune_empty_extension_table(document, name);
        Ok(())
    };
    config_core::writer::edit_config_cas(path, &edit, options).map(|_| ())
}

/// Drop `[extensions.<name>]` when clearing its last key left it empty, and
/// `[extensions]` when that left it empty too, so `--clear` restores the file's
/// shape rather than leaving empty tables behind.
fn prune_empty_extension_table(
    document: &mut config_core::writer::toml_edit::Document,
    name: &str,
) {
    let Some(section) = document.get_mut("extensions").and_then(|item| item.as_table_like_mut())
    else {
        return;
    };
    if section
        .get(name)
        .and_then(|item| item.as_table_like())
        .is_some_and(|t| t.is_empty())
    {
        section.remove(name);
    }
    if section.is_empty() {
        document.remove("extensions");
    }
}

/// The merged document and provenance `config` would resolve to if the layer
/// at `target` set `key` to `value` (`None`: removed it), every other layer
/// unchanged.
///
/// The provenance already holds every layer's unmasked value of `key`
/// (`changes`), so the new winner is the highest of those with the target's
/// entry replaced. A pin below the target is refused before this is reached;
/// a pin at or above the target already masks every layer above the pinning
/// one out of `changes`, so the highest remaining entry is still the winner.
fn simulate_enabled_write(
    config: &ConfigResult,
    key: &str,
    target: Scope,
    value: Option<J>,
) -> (J, config_core::provenance::Provenance) {
    let mut provenance = config.provenance.clone();
    let mut history: Vec<(Scope, J)> = provenance
        .changes
        .get(key)
        .map(|entries| entries.iter().filter(|(scope, _)| *scope != target).cloned().collect())
        .unwrap_or_default();
    if let Some(value) = value {
        history.push((target, value));
    }
    // Stable: two entries of one scope keep their merge order.
    history.sort_by_key(|(scope, _)| *scope);

    let mut merged = config.resolved_json.clone();
    let name = key
        .strip_prefix("extensions.")
        .and_then(|rest| rest.strip_suffix(".enabled"))
        .expect("an enablement key");
    match history.last().cloned() {
        Some((scope, winning)) => {
            fragment::per_extra_entry(&mut merged, name).insert("enabled".to_string(), winning);
            provenance.winner.insert(key.to_string(), scope);
            provenance.changes.insert(key.to_string(), history);
        }
        None => {
            if let Some(entry) = merged
                .get_mut("extensions")
                .and_then(|e| e.get_mut(name))
                .and_then(J::as_object_mut)
            {
                entry.remove("enabled");
            }
            provenance.winner.remove(key);
            provenance.changes.remove(key);
        }
    }
    (merged, provenance)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-Hosted-Fleet M9: `ah extensions disable --clear` commits a
    /// format-preserving patch through the compare-and-swap writer. Comments and
    /// unrelated keys survive, the emptied tables are pruned, and an edit made
    /// in an editor inside the race window is kept.
    #[test]
    #[serial_test::parallel(env)]
    fn test_extensions_clear_keeps_comments_and_a_concurrent_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# mine\nui = \"tui\" # keep\n\n[extensions.alpha]\nenabled = true\n\n\
             # beta stays\n[extensions.beta]\nenabled = false\n",
        )
        .unwrap();
        config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || {
                clear_enabled_key(
                    &path,
                    "extensions.alpha.enabled",
                    "alpha",
                    &config_core::writer::CasOptions::default(),
                )
            },
        )
        .expect("clear");
        let text = std::fs::read_to_string(&path).unwrap();
        for kept in [
            "# mine",
            "ui = \"tui\" # keep",
            "# beta stays",
            "# from an editor",
            "theirs = true",
        ] {
            assert!(text.contains(kept), "lost `{kept}`:\n{text}");
        }
        assert!(
            !text.contains("[extensions.alpha]"),
            "the emptied table is pruned:\n{text}"
        );
        let parsed: toml::Value = text.parse().unwrap();
        assert_eq!(
            parsed["extensions"]["beta"]["enabled"].as_bool(),
            Some(false)
        );
    }
}
