// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loading the trusted `[plugin-host]` table from the layered configuration.
//!
//! [`effective_policy`] turns an owner's resolved configuration
//! ([`config_core::Resolved`], the same document and provenance every other
//! consumer reads) into the [`PluginHostPolicy`] its
//! [`PluginHost`](crate::PluginHost)s run under. The unified daemon and each
//! foreground Active Proxy (both the `ah` binary) call it with the
//! configuration they already loaded; it reads nothing itself.
//!
//! # Trusted scopes only
//!
//! The table is trusted policy (`specs/Plugin-Framework.md` §"Trusted
//! `[plugin-host]` policy"): it sets the limits a plugin runs under, so a
//! repository a developer merely cloned must not set them. Scope trust is the
//! policy floor's single definition, [`config_core::Scope::trust_tier`]
//! (`specs/Configuration.md` §"Security-critical keys and the monotonic policy
//! floor"); this module decides with an exhaustive `match` over its tiers:
//!
//! | tier | scopes | `[plugin-host]` |
//! |---|---|---|
//! | `Untrusted` | `repo` (`.agents/config.toml`), `repo-user` (`.agents/config.user.toml`) | **refused** |
//! | `InvokingUser` | `--config`, flags (and `AH_*` variables, whose flat keys cannot express the table) | accepted |
//! | `Configured` | system, user, the database layers | accepted |
//!
//! An untrusted scope that sets any `[plugin-host]` key is **refused**
//! ([`ConfigError::UntrustedScope`]) — the same answer the repository gives
//! other trusted-only settings (a repository-scope plaintext credential-storage
//! request, a repository-scope secret-shielding source outside the workspace):
//! a refusal the operator sees, not a silent drop. It is refused even when it
//! would only tighten, because the table is not a lattice key: a manifest's
//! tightening goes through [`PluginHostPolicy::tighten`], not through the
//! repository's configuration. A value an untrusted layer wrote that a
//! trusted scope's pin (`enforced`) masked never reaches the resolved
//! document, so it is not refused (the pin already neutralised it, and
//! refusing would let the repository defeat the pin by halting plugins).
//!
//! The refusal reads the post-mask history, so it is sound only because an
//! untrusted scope's *own* pin cannot mask a trusted value without the scope
//! setting the key: `config-core` applies a `repo`/`repo-user` pin
//! (`enforced = ["plugin-host"]`) only to the keys that layer sets, and
//! records the rest in `Provenance::refused_pins` (`specs/Configuration.md`
//! §"Non-overridable pins (generalized)"). A repository that sets and pins a
//! key is refused here like any other that sets one.
//!
//! # Every invalid value is refused, never dropped silently
//!
//! * A file layer whose `[plugin-host]` content fails the schema — an unknown
//!   key, a non-integer, a value outside a knob's hard floor/ceiling (the
//!   schema carries both) — is dropped *whole* by the configuration engine
//!   (`FileLayerPolicy::IgnoreInvalid`, with a warning). Running on the
//!   remaining layers would silently replace the operator's policy with
//!   defaults, so such a fault is refused ([`ConfigError::LayerRejected`],
//!   or [`ConfigError::UntrustedScope`] when the layer is untrusted).
//! * Layers the engine does not validate against the schema (the injected
//!   database layers, flags) reach the merged table unchecked; it is
//!   checked here key by key ([`ConfigError::UnknownKey`],
//!   [`ConfigError::NotAnInteger`], [`ConfigError::NotATable`]) and then by
//!   [`PluginHostPolicy::from_config`] (hard bounds and the cross-key rules,
//!   [`ConfigError::Policy`]).
//!
//! A layer dropped for a fault *outside* `[plugin-host]` cannot be told apart
//! from one that never set the table (its faults name only the bad keys); the
//! engine warns about it, and the policy is computed from the layers that
//! loaded.
//!
//! No error quotes a configuration value except [`ConfigError::Policy`]'s
//! bound violations, which name the offending number of a `[plugin-host]`
//! knob (never a secret).

use config_core::{LayerFault, LayerLoadError, LayerLoadErrorKind, Resolved, Scope};
use serde_json::Value;

use ah_config_types::plugin_host::TABLE;
use ah_config_types::policy_floor::ConfigScopeTier;

use crate::policy::{Knob, PluginHostPolicy, PluginHostPolicyConfig, PolicyError};

/// Why the layered configuration yields no `[plugin-host]` policy.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// An untrusted scope (a repository's `.agents/config.toml` or
    /// `.agents/config.user.toml`) set a `[plugin-host]` key.
    #[error(
        "plugin_host_untrusted_scope: the {scope} scope set `{key}`; [plugin-host] is trusted \
         policy and may be set only from the system, user, database, environment, --config or \
         flag scopes"
    )]
    UntrustedScope {
        /// The scope's policy tag (`repo`, `repo-user`).
        scope: &'static str,
        /// The dotted key it set.
        key: String,
    },
    /// A trusted scope's file layer was dropped because its `[plugin-host]`
    /// content failed the schema.
    #[error(
        "plugin_host_layer_rejected: the {scope}-scope configuration layer at {path} was not \
         loaded because `{key}` is invalid ({problem}); fix it before plugins can start"
    )]
    LayerRejected {
        /// The scope's policy tag.
        scope: &'static str,
        /// The layer's file.
        path: std::path::PathBuf,
        /// The offending dotted key.
        key: String,
        /// The schema's reason, which never quotes the value.
        problem: String,
    },
    /// `plugin-host` is not a table.
    #[error("plugin_host_not_a_table: `plugin-host` must be a table")]
    NotATable,
    /// The merged table carries a key that is not a knob.
    #[error("plugin_host_unknown_key: `plugin-host.{key}` is not a [plugin-host] key")]
    UnknownKey {
        /// The unknown key.
        key: String,
    },
    /// A knob's merged value is not a non-negative integer.
    #[error("plugin_host_not_an_integer: `plugin-host.{key}` must be a non-negative integer")]
    NotAnInteger {
        /// The knob's key.
        key: &'static str,
    },
    /// The merged values are outside a knob's hard bounds or cannot be
    /// honoured together.
    #[error("plugin_host_invalid_policy: {0}")]
    Policy(#[from] PolicyError),
}

impl ConfigError {
    /// The stable, greppable identifier (also the first word of the message).
    pub const fn id(&self) -> &'static str {
        match self {
            Self::UntrustedScope { .. } => "plugin_host_untrusted_scope",
            Self::LayerRejected { .. } => "plugin_host_layer_rejected",
            Self::NotATable => "plugin_host_not_a_table",
            Self::UnknownKey { .. } => "plugin_host_unknown_key",
            Self::NotAnInteger { .. } => "plugin_host_not_an_integer",
            Self::Policy(_) => "plugin_host_invalid_policy",
        }
    }
}

/// The effective `[plugin-host]` policy of a resolved layered configuration:
/// the merged table from trusted scopes, with omitted keys at their defaults,
/// every value inside its hard bounds and the combination satisfiable. With
/// no scope setting the table this is [`PluginHostPolicy::default`].
///
/// See the [module docs](self) for what is refused and why.
pub fn effective_policy(resolved: &Resolved) -> Result<PluginHostPolicy, ConfigError> {
    // Who set the table: every key some layer contributed to the merged
    // document, with its scope (lowest precedence first).
    for (key, changes) in &resolved.provenance.changes {
        if !in_table(key) {
            continue;
        }
        for (scope, _) in changes {
            refuse_untrusted(*scope, key)?;
        }
    }
    // File layers dropped because of their `[plugin-host]` content.
    for layer in &resolved.layer_errors {
        refuse_rejected_layer(layer)?;
    }
    let config = table_config(resolved.json.get(TABLE))?;
    Ok(PluginHostPolicy::from_config(&config)?)
}

/// Whether the dotted `key` is the table or lies in it.
fn in_table(key: &str) -> bool {
    key.strip_prefix(TABLE)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// Refuse `key` set by `scope` unless the scope is trusted.
fn refuse_untrusted(scope: Scope, key: &str) -> Result<(), ConfigError> {
    match scope.trust_tier() {
        ConfigScopeTier::Untrusted => Err(ConfigError::UntrustedScope {
            scope: scope.policy_tag(),
            key: key.to_owned(),
        }),
        ConfigScopeTier::InvokingUser | ConfigScopeTier::Configured => Ok(()),
    }
}

/// Refuse a layer the engine dropped because of a `[plugin-host]` fault.
fn refuse_rejected_layer(layer: &LayerLoadError) -> Result<(), ConfigError> {
    if layer.kind != LayerLoadErrorKind::Invalid {
        return Ok(());
    }
    for fault in &layer.faults {
        let LayerFault::Key { key, problem } = fault else {
            continue;
        };
        if !in_table(key) {
            continue;
        }
        refuse_untrusted(layer.scope, key)?;
        return Err(ConfigError::LayerRejected {
            scope: layer.scope.policy_tag(),
            path: layer.path.clone(),
            key: key.clone(),
            problem: problem.clone(),
        });
    }
    Ok(())
}

/// The merged `[plugin-host]` table as a [`PluginHostPolicyConfig`], checked
/// key by key without quoting any value.
fn table_config(table: Option<&Value>) -> Result<PluginHostPolicyConfig, ConfigError> {
    let mut config = PluginHostPolicyConfig::default();
    let entries = match table {
        None | Some(Value::Null) => return Ok(config),
        Some(Value::Object(entries)) => entries,
        Some(_) => return Err(ConfigError::NotATable),
    };
    for (key, value) in entries {
        let knob =
            Knob::from_key(key).ok_or_else(|| ConfigError::UnknownKey { key: key.clone() })?;
        let value = value.as_u64().ok_or(ConfigError::NotAnInteger { key: knob.key() })?;
        config.set(knob, Some(value));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table-membership test the scope checks rely on: the table itself
    /// and its keys, not a key that merely starts with the same letters.
    #[test]
    fn only_the_table_and_its_keys_are_in_the_table() {
        crate::test_log::logged("only_the_table_and_its_keys_are_in_the_table", |log| {
            for (key, expected) in [
                ("plugin-host", true),
                ("plugin-host.max-crashes", true),
                ("plugin-hosts", false),
                ("plugin-host-max-crashes", false),
                ("plugin", false),
                ("experimental.plugins", false),
                ("", false),
            ] {
                crate::test_log::ensure!(
                    log,
                    in_table(key) == expected,
                    "in_table({key:?}) should be {expected}"
                );
            }
            Ok(())
        });
    }
}
