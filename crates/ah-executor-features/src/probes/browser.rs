// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser-automation engine detection.
//!
//! Checks for `chromium` / `chrome` / `firefox` / `webkit` binaries on
//! the PATH. The headed/headless flag is inferred from the presence of
//! a display (`DISPLAY` or `WAYLAND_DISPLAY` on Linux; assumed headed
//! on macOS/Windows).

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct BrowserAutomationProbe;

fn which_first(candidates: &[&str]) -> Option<String> {
    for c in candidates {
        if which::which(c).is_ok() {
            return Some((*c).to_string());
        }
    }
    None
}

fn detect_engines() -> Vec<String> {
    let mut engines = Vec::new();
    if which_first(&["chromium", "chromium-browser", "google-chrome", "chrome"]).is_some() {
        engines.push("chromium".to_string());
    }
    if which_first(&["firefox", "firefox-bin"]).is_some() {
        engines.push("firefox".to_string());
    }
    // WebKit is detected via `webkit2gtk` libs or Safari on macOS; we
    // treat macOS as always providing it (Safari ships with the OS)
    // and otherwise look for an explicit `epiphany`/`webkit` binary.
    let has_webkit = cfg!(target_os = "macos") || which_first(&["epiphany", "webkit"]).is_some();
    if has_webkit {
        engines.push("webkit".to_string());
    }
    engines
}

fn host_is_headed() -> bool {
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        return true;
    }
    // Linux: headed iff a display is available.
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[async_trait]
impl Probe for BrowserAutomationProbe {
    fn id(&self) -> &str {
        "browser-automation"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let engines = detect_engines();
        if engines.is_empty() {
            return Ok(None);
        }

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        attributes.insert(
            "engines".to_string(),
            serde_json::Value::Array(
                engines.iter().map(|e| serde_json::Value::String(e.clone())).collect(),
            ),
        );
        attributes.insert(
            "headed".to_string(),
            serde_json::Value::Bool(host_is_headed()),
        );
        // Both flags are hard-coded to true for v1: they reflect the
        // AH browser primitive's capabilities (CDP screencast + VNC
        // bridge) rather than the specific engine binary. A later
        // milestone will refine these with engine-version-derived
        // facts (e.g. headless mode requires Chromium >= 112 for the
        // new headless implementation).
        attributes.insert("cdp_screencast".to_string(), serde_json::Value::Bool(true));
        attributes.insert("vnc".to_string(), serde_json::Value::Bool(true));

        Ok(Some(FeatureDescriptor {
            name: (*canonical::BROWSER_AUTOMATION).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_non_empty() {
        assert!(!BrowserAutomationProbe::default().id().is_empty());
    }

    #[tokio::test]
    async fn probe_does_not_panic_when_no_browsers() {
        // Even if no browsers are on PATH, the probe must Ok(None) — not panic.
        let probe = BrowserAutomationProbe::default();
        let _ = probe.run().await.expect("probe must not error");
    }
}
