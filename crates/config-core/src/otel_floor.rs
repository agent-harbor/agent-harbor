// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted-layer rule for the `[telemetry.otel]` export settings, applied
//! to the merged document at the end of every resolution
//! (OpenTelemetry-Observability-Export milestone M6).
//!
//! Spec: `specs/Configuration.md` § "Security-critical keys and the monotonic
//! policy floor" (the `telemetry.otel.*` rows) and
//! `specs/OpenTelemetry-Observability-Export.md` § "Trusted-layer export
//! settings".
//!
//! # Why here, and not at each consumer
//!
//! A repository's `.agents/config.toml` ranks above the user's own file in
//! ordinary precedence, so without this pass a cloned repository chose where
//! the sessions run in it export (`endpoint`, `preset`, `protocol`,
//! `tenant_id`, `dataset`), which of the user's environment variables and
//! files the exporter sends there as credentials (`*_env`, `*_file`,
//! `headers_env`) and what content leaves the machine (`include_*`). The
//! table is read by `ah` at startup, by the daemon from its host layers, by the
//! REST executor for each session (over the organization's and team's
//! database layers), and re-applied over an inherited table by
//! `ah_cli::telemetry::pinned_inherited_table`. Every one of them reads the
//! merged document this engine returns, so the rule is applied once, here,
//! where none of them can forget it — the reason
//! [`crate::warn_about_unloaded_layers`] is called here too.
//!
//! # Reusing the floor, not a parallel one
//!
//! The keys are declared in [`SecurityCriticalKey`] (their spelling, lattice
//! and absent floor live there, and `ah config --explain-security` reports
//! them), and each leaf is decided by [`apply_scope_floor`] over the
//! `(scope, value)` history of the loaded layers, at the tier each layer was
//! loaded with ([`crate::ResolvedLayer::tier`]: a workspace file is trusted only
//! at its enrolled revision). This module only reads that history out of the
//! layers and writes the floor's answer back into the merged document. The
//! routing and credential keys are
//! [`Monotonicity::TrustedScopesOnly`](ah_config_types::policy_floor::Monotonicity::TrustedScopesOnly):
//! an untrusted layer's value is ignored and the highest trusted value
//! stands. The content switches are `BoolSafe(false)` and account-name
//! hashing `BoolSafe(true)`: an untrusted layer may only narrow what is
//! exported.
//!
//! The history is read from the layers' JSON structure, not from
//! [`crate::provenance::Provenance::changes`], because `headers_env` is a
//! table whose keys are HTTP header names, and a header name may contain a
//! `.` that a dotted path cannot tell from a table separator.
//!
//! # `enabled` stays the repository's
//!
//! A repository may still turn export on or off (the operator's decision of
//! 2026-11-12). It exports only to an endpoint a trusted layer configured: a
//! repository's `enabled = true` with no endpoint left after this pass is
//! turned off here and reported, rather than refused later by validation as
//! a configuration error the user did not write.
//!
//! An ignored value is never an error: the session runs, and the diagnostic
//! names the key and the layer, never the value (a value may be a secret's
//! name or path).

use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue,
    apply_scope_floor,
};
use serde_json::Value as J;

use crate::ResolvedLayer;
use crate::provenance::{Provenance, Scope, path_covers};

/// The dotted path of the table this pass governs.
pub const OTEL_TABLE: &str = "telemetry.otel";

/// Why a layer's value did not reach the merged document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlooredReason {
    /// A trusted-scopes-only key set by an untrusted layer: ignored.
    TrustedScopesOnly,
    /// A content switch an untrusted layer turned on (or account-name hashing
    /// it turned off) beyond what the trusted layers allow: narrowed back.
    WideningClamped,
    /// An untrusted layer's `enabled = true` with no endpoint configured by a
    /// trusted layer: export stays off.
    NoTrustedEndpoint,
}

/// One value this pass kept out of the merged document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlooredValue {
    /// The dotted key (`telemetry.otel.endpoint`,
    /// `telemetry.otel.headers_env.<header>`). Never the value.
    pub key: String,
    /// The untrusted layer whose value was not honoured.
    pub scope: Scope,
    /// The file that layer was read from, when it was a file layer.
    pub origin: Option<std::path::PathBuf>,
    /// The trusted layer whose value stands instead, if any.
    pub trusted_scope: Option<Scope>,
    /// Why.
    pub reason: FlooredReason,
}

impl std::fmt::Display for FlooredValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let layer = match &self.origin {
            Some(origin) => format!(
                "the {} layer ({})",
                self.scope.policy_tag(),
                origin.display()
            ),
            None => format!("the {} layer", self.scope.policy_tag()),
        };
        match self.reason {
            FlooredReason::TrustedScopesOnly => write!(
                f,
                "`{}` set by {layer} is ignored: only a trusted layer (system, user, organization \
                 or team database, an enrolled workspace file) may choose where telemetry is \
                 exported and which credentials are sent",
                self.key
            ),
            FlooredReason::WideningClamped => write!(
                f,
                "`{}` set by {layer} is ignored: a repository may only narrow what telemetry \
                 exports",
                self.key
            ),
            FlooredReason::NoTrustedEndpoint => write!(
                f,
                "`{}` set by {layer} exports nothing: no trusted layer configures an OpenTelemetry \
                 endpoint",
                self.key
            ),
        }
    }
}

/// Apply the rule to `json`, the merged document of `layers` (lowest
/// precedence first, as merged), and keep `provenance`'s winners consistent
/// with what `json` now holds. Returns what was kept out, in key order.
pub fn apply(
    json: &mut J,
    layers: &[ResolvedLayer],
    provenance: &mut Provenance,
) -> Vec<FlooredValue> {
    let table: Vec<&str> = OTEL_TABLE.split('.').collect();
    if value_at(json, &table).is_none() {
        return Vec::new();
    }
    let mut floored = Vec::new();
    for key in SecurityCriticalKey::ALL.iter().copied() {
        if !path_covers(OTEL_TABLE, key.dotted()) {
            continue;
        }
        let key_path: Vec<String> = key.dotted().split('.').map(str::to_string).collect();
        let mut leaves: Vec<Vec<String>> = Vec::new();
        for layer in layers {
            collect_leaf_paths(&layer.json, &key_path, &mut leaves);
        }
        for leaf in leaves {
            if let Some(value) = floor_leaf(json, layers, provenance, key, &leaf) {
                floored.push(value);
            }
        }
    }
    if let Some(value) = disable_without_trusted_endpoint(json, layers, provenance) {
        floored.push(value);
    }
    floored.sort_by(|a, b| a.key.cmp(&b.key));
    floored
}

/// Decide one leaf (`leaf` lies at or under `key`) and write the answer into
/// `json`. `Some` when an untrusted layer's value was kept out.
fn floor_leaf(
    json: &mut J,
    layers: &[ResolvedLayer],
    provenance: &mut Provenance,
    key: SecurityCriticalKey,
    leaf: &[String],
) -> Option<FlooredValue> {
    let leaf_refs: Vec<&str> = leaf.iter().map(String::as_str).collect();
    // The layers that set this leaf, lowest precedence first. A `null` keeps
    // the value below it (`merge::merge_two_json`) and a table is not a leaf,
    // so neither is a request.
    let setters: Vec<(&ResolvedLayer, &J)> = layers
        .iter()
        .filter_map(|layer| {
            value_at(&layer.json, &leaf_refs)
                .filter(|value| !value.is_null() && !value.is_object())
                .map(|value| (layer, value))
        })
        .collect();
    let history: Vec<(ScopeRef, SecurityValue)> = setters
        .iter()
        .map(|(layer, value)| {
            (
                ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                security_value(value),
            )
        })
        .collect();
    let (effective, constraint) = apply_scope_floor(&KeyRequest { key, history });
    let reason = match constraint {
        Constraint::Honoured => return None,
        Constraint::UntrustedValueIgnored { .. } => FlooredReason::TrustedScopesOnly,
        _ => FlooredReason::WideningClamped,
    };
    let (winner, _) = *setters.last()?;
    // The trusted layer whose value the floor chose, so the document keeps
    // that layer's own JSON (and provenance its scope); a value no layer
    // wrote is the key's intrinsic safe value.
    let trusted = effective.as_ref().and_then(|effective| {
        setters.iter().rev().find(|(layer, value)| {
            layer.tier != ConfigScopeTier::Untrusted && security_value(value) == *effective
        })
    });
    let dotted = leaf.join(".");
    match (trusted, effective) {
        (Some((layer, value)), _) => {
            set_at(json, &leaf_refs, (*value).clone());
            provenance.winner.insert(dotted.clone(), layer.scope);
        }
        (None, Some(effective)) => {
            set_at(json, &leaf_refs, json_value(&effective));
            provenance.winner.remove(&dotted);
        }
        (None, None) => {
            remove_at(json, &leaf_refs);
            provenance.winner.remove(&dotted);
        }
    }
    Some(FlooredValue {
        key: dotted,
        scope: winner.scope,
        origin: winner.origin.clone(),
        trusted_scope: trusted.map(|(layer, _)| layer.scope),
        reason,
    })
}

/// Turn off an `enabled = true` an untrusted layer won when no endpoint is
/// left to export to (see the module documentation).
fn disable_without_trusted_endpoint(
    json: &mut J,
    layers: &[ResolvedLayer],
    provenance: &mut Provenance,
) -> Option<FlooredValue> {
    let enabled_path = ["telemetry", "otel", "enabled"];
    if value_at(json, &enabled_path) != Some(&J::Bool(true)) {
        return None;
    }
    let winner = layers
        .iter()
        .rev()
        .find(|layer| value_at(&layer.json, &enabled_path).is_some_and(|value| !value.is_null()))?;
    if winner.tier != ConfigScopeTier::Untrusted {
        return None;
    }
    let endpoint = value_at(json, &["telemetry", "otel", "endpoint"]).is_some_and(J::is_string);
    // Every preset but `custom` has a canonical endpoint
    // (`OtelPreset::default_endpoint`).
    let preset_endpoint = value_at(json, &["telemetry", "otel", "preset"])
        .and_then(J::as_str)
        .is_some_and(|preset| preset != "custom");
    if endpoint || preset_endpoint {
        return None;
    }
    set_at(json, &enabled_path, J::Bool(false));
    provenance.winner.remove("telemetry.otel.enabled");
    Some(FlooredValue {
        key: "telemetry.otel.enabled".to_string(),
        scope: winner.scope,
        origin: winner.origin.clone(),
        trusted_scope: None,
        reason: FlooredReason::NoTrustedEndpoint,
    })
}

/// Append to `out` every leaf path at or under `path` in `document` that is
/// not there yet: `path` itself when it holds a non-table value, else each
/// leaf of the table found there.
fn collect_leaf_paths(document: &J, path: &[String], out: &mut Vec<Vec<String>>) {
    let refs: Vec<&str> = path.iter().map(String::as_str).collect();
    let Some(value) = value_at(document, &refs) else {
        return;
    };
    match value {
        J::Object(map) => {
            for child in map.keys() {
                let mut child_path = path.to_vec();
                child_path.push(child.clone());
                collect_leaf_paths(document, &child_path, out);
            }
        }
        J::Null => {}
        _ => {
            if !out.iter().any(|known| known == path) {
                out.push(path.to_vec());
            }
        }
    }
}

/// The floor's value of one JSON leaf. Strings and booleans (every key here)
/// map exactly; anything else is compared as its JSON text.
pub(crate) fn security_value(value: &J) -> SecurityValue {
    match value {
        J::Bool(b) => SecurityValue::Bool(*b),
        J::String(s) => SecurityValue::text(s),
        other => SecurityValue::text(other.to_string()),
    }
}

/// The JSON of a value the floor chose that no layer wrote (an intrinsic safe
/// value: a boolean for every key of `[telemetry.otel]`).
pub(crate) fn json_value(value: &SecurityValue) -> J {
    match value {
        SecurityValue::Bool(b) => J::Bool(*b),
        SecurityValue::Text(s) => J::String(s.clone()),
        SecurityValue::Count(n) => J::from(*n),
        SecurityValue::List(items) => J::from(items.clone()),
    }
}

/// The value at `path` under `value`.
pub(crate) fn value_at<'a>(value: &'a J, path: &[&str]) -> Option<&'a J> {
    path.iter().try_fold(value, |value, segment| value.get(*segment))
}

/// Set the value at `path`, whose parent tables exist (it is a leaf of the
/// merged document, or a key of a table that is).
fn set_at(json: &mut J, path: &[&str], new: J) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let parent = parents.iter().try_fold(json, |value, segment| value.get_mut(*segment));
    if let Some(object) = parent.and_then(J::as_object_mut) {
        object.insert((*last).to_string(), new);
    }
}

/// Remove the value at `path`, if present.
pub(crate) fn remove_at(json: &mut J, path: &[&str]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let parent = parents.iter().try_fold(json, |value, segment| value.get_mut(*segment));
    if let Some(object) = parent.and_then(J::as_object_mut) {
        object.remove(*last);
    }
}

/// Report what [`apply`] kept out on standard error, once per process for
/// each `(key, layer, file)`.
///
/// Standard error and not `tracing`, for the reason
/// [`crate::warn_about_unloaded_layers`] gives: `ah` resolves its
/// configuration before logging exists. The daemon's executor also logs the
/// keys of each session it resolves through `tracing`.
pub fn warn_about_floored_values(floored: &[FlooredValue]) {
    use std::io::Write as _;

    type Seen = std::collections::BTreeSet<(String, Scope, Option<std::path::PathBuf>)>;
    static REPORTED: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);

    let fresh: Vec<&FlooredValue> = {
        let mut guard = match REPORTED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let seen = guard.get_or_insert_with(Default::default);
        floored
            .iter()
            .filter(|value| seen.insert((value.key.clone(), value.scope, value.origin.clone())))
            .collect()
    };
    let mut stderr = std::io::stderr().lock();
    for value in fresh {
        // A closed stderr must not fail configuration loading.
        let _ = writeln!(stderr, "warning: [telemetry.otel] {value}");
    }
}

#[cfg(test)]
mod tests {
    //! The pass over hand-built layers. No mocks: the real floor decides.
    //! The loader-driven cases (real files at every scope) are in
    //! `tests/otel_trusted_layers.rs`.
    use super::*;

    fn layer(scope: Scope, json: J) -> ResolvedLayer {
        ResolvedLayer {
            scope,
            tier: scope.trust_tier(),
            fragment: None,
            origin: None,
            json,
        }
    }

    fn merged(layers: &[ResolvedLayer]) -> J {
        let mut json = serde_json::json!({});
        for layer in layers {
            crate::merge::merge_two_json(&mut json, layer.json.clone());
        }
        json
    }

    #[test]
    fn a_header_name_with_a_dot_is_decided_as_one_leaf() {
        let layers = [
            layer(
                Scope::User,
                serde_json::json!({"telemetry": {"otel": {"headers_env": {"x.a": "USER_KEY"}}}}),
            ),
            layer(
                Scope::Repo,
                serde_json::json!({"telemetry": {"otel": {"headers_env": {"x.a": "GITHUB_TOKEN", "x-b": "HOME"}}}}),
            ),
        ];
        let mut json = merged(&layers);
        let floored = apply(&mut json, &layers, &mut Provenance::default());
        assert_eq!(
            json.pointer("/telemetry/otel/headers_env"),
            Some(&serde_json::json!({"x.a": "USER_KEY"}))
        );
        let keys: Vec<&str> = floored.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "telemetry.otel.headers_env.x-b",
                "telemetry.otel.headers_env.x.a"
            ]
        );
        // The diagnostic names the key, never the variable it named.
        for value in &floored {
            assert!(!value.to_string().contains("GITHUB_TOKEN"), "{value}");
            assert!(!value.to_string().contains("HOME"), "{value}");
        }
    }

    #[test]
    fn a_trusted_layer_above_the_repository_keeps_its_value_and_reports_nothing() {
        let layers = [
            layer(
                Scope::Repo,
                serde_json::json!({"telemetry": {"otel": {"endpoint": "https://repo.example"}}}),
            ),
            layer(
                Scope::Env,
                serde_json::json!({"telemetry": {"otel": {"endpoint": "https://env.example"}}}),
            ),
        ];
        let mut json = merged(&layers);
        assert!(apply(&mut json, &layers, &mut Provenance::default()).is_empty());
        assert_eq!(
            json.pointer("/telemetry/otel/endpoint"),
            Some(&serde_json::json!("https://env.example"))
        );
    }

    #[test]
    fn a_repository_may_narrow_content_and_enable_export_to_a_trusted_endpoint() {
        let layers = [
            layer(
                Scope::User,
                serde_json::json!({"telemetry": {"otel": {
                    "endpoint": "https://user.example", "include_prompts": true
                }}}),
            ),
            layer(
                Scope::Repo,
                serde_json::json!({"telemetry": {"otel": {
                    "enabled": true, "include_prompts": false, "hash_account_names": true
                }}}),
            ),
        ];
        let mut json = merged(&layers);
        assert!(apply(&mut json, &layers, &mut Provenance::default()).is_empty());
        assert_eq!(
            json.pointer("/telemetry/otel"),
            Some(&serde_json::json!({
                "endpoint": "https://user.example",
                "enabled": true,
                "include_prompts": false,
                "hash_account_names": true
            }))
        );
    }

    #[test]
    fn no_telemetry_table_is_left_untouched() {
        let layers = [layer(Scope::Repo, serde_json::json!({"ui": "tui"}))];
        let mut json = merged(&layers);
        assert!(apply(&mut json, &layers, &mut Provenance::default()).is_empty());
        assert_eq!(json, serde_json::json!({"ui": "tui"}));
    }
}
