// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! With `experimental.plugins` off, the core admits no plugin and exposes no
//! plugin surface — the framework is entirely inert.

mod common;

use ah_plugin_protocol::gate;
use ah_plugin_protocol::messages::{HelloParams, Message};

fn discovered_manifests() -> Vec<ah_plugin_protocol::PluginManifest> {
    // The manifests a running Plugin Host would have relayed in `hello`.
    let msg: Message = serde_json::from_value(common::load_golden("hello")).unwrap();
    let hello: HelloParams = msg.params_as().unwrap();
    hello.plugins
}

#[test]
fn test_plugin_disabled_without_flag() {
    let discovered = discovered_manifests();
    assert_eq!(discovered.len(), 1, "the fixture host loaded one plugin");

    // 1. Flag entirely absent ⇒ disabled.
    let no_config = serde_json::json!({});
    assert!(!gate::plugins_enabled(&no_config));
    assert!(!gate::surface_exposed(&no_config));
    assert!(
        gate::admit_manifests(&no_config, discovered.clone()).is_empty(),
        "no plugin may be admitted when the flag is absent"
    );

    // 2. Flag explicitly false ⇒ disabled.
    let off = serde_json::json!({ "experimental": { "plugins": false } });
    assert!(!gate::plugins_enabled(&off));
    assert!(!gate::surface_exposed(&off));
    assert!(gate::admit_manifests(&off, discovered.clone()).is_empty());

    // 3. Only an explicit opt-in admits the plugin and exposes a surface.
    let on = serde_json::json!({ "experimental": { "plugins": true } });
    assert!(gate::plugins_enabled(&on));
    assert!(gate::surface_exposed(&on));
    assert_eq!(gate::admit_manifests(&on, discovered.clone()).len(), 1);
}
