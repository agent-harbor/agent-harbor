// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `experimental.plugins` gate, applied core-side.
//!
//! The whole framework is inert unless a config layer set
//! `experimental.plugins = true`. This module is the single choke point the core
//! consults before it spawns the Plugin Host, admits any loaded manifest, or
//! relays any frame. When the gate is closed, [`admit_manifests`] returns an
//! empty set and [`surface_exposed`] is false, so no plugin surface exists.

use crate::messages::PluginManifest;
use serde_json::Value;

/// Read `experimental.plugins` from a resolved config JSON. Off unless a layer
/// explicitly set it to `true`.
pub fn plugins_enabled(config: &Value) -> bool {
    config
        .get("experimental")
        .and_then(|e| e.get("plugins"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Admit loaded plugin manifests through the gate: the discovered manifests when
/// enabled, or nothing at all when disabled.
pub fn admit_manifests(config: &Value, discovered: Vec<PluginManifest>) -> Vec<PluginManifest> {
    if plugins_enabled(config) {
        discovered
    } else {
        Vec::new()
    }
}

/// Whether any plugin surface may be exposed on the WebUI/TUI for this config.
pub fn surface_exposed(config: &Value) -> bool {
    plugins_enabled(config)
}
