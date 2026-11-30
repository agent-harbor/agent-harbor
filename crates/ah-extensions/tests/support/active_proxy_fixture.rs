// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared mixed-package fixture for real library/CLI/HTTP consumers. Empty code
//! bytes exercise packaging only; the separate native probe proves no execution.

use ah_extensions::active_proxy::{ActiveProxyManifest, Platform};
use std::path::Path;

pub fn manifest() -> ActiveProxyManifest {
    let mut manifest: ActiveProxyManifest =
        toml::from_str(include_str!("../fixtures/active_proxy_v1.toml")).unwrap();
    let platform = Platform::current().expect("supported fixture platform");
    manifest.platforms = vec![platform];
    manifest.entrypoints[0].platform = platform;
    manifest
}

/// Add typed Active Proxy, UI and agent-native parts to an existing Extension.
pub fn append_parts(root: &Path) -> Result<ActiveProxyManifest, Box<dyn std::error::Error>> {
    let outer = std::fs::read_to_string(root.join("extra.toml"))?;
    std::fs::write(
        root.join("extra.toml"),
        format!(
            "{outer}\n[[active_proxy_plugins]]\nid='corrector'\nmanifest='active/plugin.toml'\n[[ui_plugins]]\npath='ui-panel'\n"
        ),
    )?;
    std::fs::create_dir_all(root.join("active"))?;
    std::fs::create_dir_all(root.join("ui-panel"))?;
    std::fs::write(
        root.join("ui-panel/ah-plugin.json"),
        r#"{"id":"audit-panel"}"#,
    )?;
    std::fs::write(root.join("active/plugin.exe"), b"")?;
    std::fs::write(root.join("active/data.json"), b"")?;
    let manifest = manifest();
    std::fs::write(root.join("active/plugin.toml"), toml::to_string(&manifest)?)?;
    Ok(manifest)
}
