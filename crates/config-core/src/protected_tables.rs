// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A protected key, and every table that holds one, has the kind of value it is
//! read as.
//!
//! The protected keys are the security-critical ones
//! ([`SecurityCriticalKey`]). The policy floor and the provenance know such a
//! key by its dotted path, and only a table gives its entries a path. Each key
//! has one shape ([`Shape`]), and each layer, a file as well as a database layer,
//! is checked for it before it is merged.
//!
//! An untrusted layer is checked for an unusable `command-execution-shell*` key
//! as well.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_config_types::branch::visible;
use ah_config_types::command_execution::{
    COMMAND_EXECUTION_SHELL_KEY, COMMAND_EXECUTION_SHELL_OS_PREFIX, CommandExecutionConfig,
    CommandExecutionConfigError, KNOWN_OS_SUFFIXES,
};
use ah_config_types::policy_floor::{ConfigScopeTier, SecurityCriticalKey};
use anyhow::Result;
use serde_json::Value as J;

use crate::{FileLayerPolicy, LayerFault, LayerLoadError, LayerLoadErrorKind, Scope};

/// What of `layer` is merged.
///
/// All of it, when every protected key and every table that holds one has a
/// value of its kind (or is absent, or `null`). Otherwise the layer's tier
/// decides, and `errors` gets an entry that names the layer and the keys:
///
/// - of an untrusted layer, nothing;
/// - of any other layer, everything but those values.
///
/// An untrusted layer with an unusable `command-execution-shell*` key gives
/// nothing, either, and the entry names the key.
///
/// # Errors
///
/// For a layer named with `--config`, and under
/// [`FileLayerPolicy::RejectInvalid`] for every layer read from a file.
pub(crate) fn usable_layer<'a>(
    layer: &'a J,
    scope: Scope,
    tier: ConfigScopeTier,
    origin: Option<&Path>,
    fragment: Option<&str>,
    policy: FileLayerPolicy,
    errors: &mut Vec<LayerLoadError>,
) -> Result<Option<Cow<'a, J>>> {
    let misplaced = values_of_another_kind(layer);
    let interpreters = match tier {
        ConfigScopeTier::Untrusted => unusable_interpreters(layer),
        ConfigScopeTier::Configured | ConfigScopeTier::InvokingUser => Vec::new(),
    };
    if misplaced.is_empty() && interpreters.is_empty() {
        return Ok(Some(Cow::Borrowed(layer)));
    }
    let faults: Vec<LayerFault> = misplaced
        .iter()
        .map(|(path, problem)| LayerFault::Key {
            key: if path.is_empty() {
                "(the layer's top level)".to_string()
            } else {
                path.join(".")
            },
            problem: (*problem).to_string(),
        })
        .chain(interpreters)
        .collect();
    if let Some(origin) = origin {
        anyhow::ensure!(
            scope != Scope::CliConfig && policy == FileLayerPolicy::IgnoreInvalid,
            "invalid {scope:?} configuration layer at {} — {}",
            origin.display(),
            LayerFault::join(&faults)
        );
    }
    let whole = tier == ConfigScopeTier::Untrusted || misplaced.contains_key(&Vec::new());
    errors.push(LayerLoadError {
        scope,
        path: origin.map_or_else(|| described(scope, fragment), Path::to_path_buf),
        kind: if whole {
            LayerLoadErrorKind::Invalid
        } else {
            LayerLoadErrorKind::ValueIgnored
        },
        faults,
    });
    if whole {
        return Ok(None);
    }
    let mut rest = layer.clone();
    for path in misplaced.keys() {
        remove(&mut rest, path);
    }
    Ok(Some(Cow::Owned(rest)))
}

/// What a diagnostic names for a layer that was not read from a file.
fn described(scope: Scope, fragment: Option<&str>) -> PathBuf {
    PathBuf::from(match fragment {
        Some(fragment) => format!("({} layer, fragment {fragment})", scope.policy_tag()),
        None => format!("({} layer)", scope.policy_tag()),
    })
}

/// The `command-execution-shell*` keys of `layer` that name no interpreter: each
/// by its name, and never with its value.
fn unusable_interpreters(layer: &J) -> Vec<LayerFault> {
    layer
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            key.as_str() == COMMAND_EXECUTION_SHELL_KEY
                || key.starts_with(COMMAND_EXECUTION_SHELL_OS_PREFIX)
        })
        .filter_map(|(key, value)| {
            let entry = std::iter::once((key, value.clone()));
            let problem = match CommandExecutionConfig::from_root_entries(entry) {
                Ok(_) => return None,
                Err(CommandExecutionConfigError::UnknownOsSuffix { .. }) => format!(
                    "its ending must be an operating system, one of: {}",
                    KNOWN_OS_SUFFIXES.join(", ")
                ),
                Err(CommandExecutionConfigError::InvalidValue { .. }) => {
                    "it must be a string or an array of strings".to_string()
                }
                Err(CommandExecutionConfigError::EmptyInvocation { .. }) => {
                    "it names no interpreter program".to_string()
                }
            };
            Some(LayerFault::Key {
                key: visible(key),
                problem,
            })
        })
        .collect()
}

/// What a protected key's value looks like.
#[derive(Clone, Copy)]
enum Shape {
    /// A single value, or a list of single values.
    Values,
    /// A table.
    Table,
    /// A list of tables.
    Tables,
}

impl Shape {
    /// The shape of `key`'s value, or `None` for a key of `[agent-config]`: that
    /// section types each layer on its own and judges the typed value
    /// (`ah_config_types::agent_config`).
    fn of(key: SecurityCriticalKey) -> Option<Self> {
        match key {
            SecurityCriticalKey::SecretShieldingSources => Some(Self::Tables),
            SecurityCriticalKey::TelemetryOtelHeadersEnv
            | SecurityCriticalKey::VcsActivityMetricsAuthors => Some(Self::Table),
            _ if key.dotted().starts_with("agent-config.") => None,
            _ => Some(Self::Values),
        }
    }

    /// Whether `value` has this shape. The type of a single value is the typed
    /// configuration's to check.
    fn admits(self, value: &J) -> bool {
        match (self, value) {
            (Self::Values, J::Array(items)) => {
                !items.iter().any(|item| item.is_object() || item.is_array())
            }
            (Self::Values, value) => !value.is_object(),
            (Self::Table, value) => value.is_object(),
            (Self::Tables, J::Array(items)) => items.iter().all(J::is_object),
            (Self::Tables, _) => false,
        }
    }
}

/// The paths in `layer` whose value is of another kind than a protected key at
/// or below them needs, each with what is wrong there.
fn values_of_another_kind(layer: &J) -> BTreeMap<Vec<String>, &'static str> {
    let mut found = BTreeMap::new();
    for key in SecurityCriticalKey::ALL {
        let names: Vec<&str> = key.dotted().split('.').collect();
        collect(layer, &mut Vec::new(), &names, Shape::of(*key), &mut found);
    }
    found
}

/// Walk `names` down from `node`, which is at `path`; a `*` is every entry. The
/// last name is the key itself, whose value has `shape`.
fn collect(
    node: &J,
    path: &mut Vec<String>,
    names: &[&str],
    shape: Option<Shape>,
    found: &mut BTreeMap<Vec<String>, &'static str>,
) {
    // The merge keeps the lower layers' value for a `null`.
    if node.is_null() {
        return;
    }
    let Some((name, below)) = names.split_first() else {
        if shape.is_some_and(|shape| !shape.admits(node)) {
            found.insert(
                path.clone(),
                "it is a protected key and holds a value of another kind",
            );
        }
        return;
    };
    let J::Object(entries) = node else {
        found.insert(path.clone(), "it holds a protected key and must be a table");
        return;
    };
    for (entry, value) in entries {
        if *name == "*" || entry == name {
            path.push(entry.clone());
            collect(value, path, below, shape, found);
            path.pop();
        }
    }
}

/// Remove the value at `path`. The path is a list, because an entry's name may
/// hold a `.`.
fn remove(node: &mut J, path: &[String]) {
    let Some((name, below)) = path.split_first() else {
        return;
    };
    let J::Object(entries) = node else {
        return;
    };
    if below.is_empty() {
        entries.remove(name);
    } else if let Some(next) = entries.get_mut(name) {
        remove(next, below);
    }
}
