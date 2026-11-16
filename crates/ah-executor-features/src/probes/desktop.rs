// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop-automation backend detection (AT-SPI / NSAccessibility / UI Automation).

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct DesktopAutomationProbe;

#[derive(Debug, Clone)]
struct DesktopDetection {
    os_tag: &'static str,
    accessibility_backend: &'static str,
}

#[cfg(target_os = "linux")]
async fn detect_desktop() -> Option<DesktopDetection> {
    // AT-SPI: bus socket lives at /run/user/<uid>/at-spi/bus or
    // there's an at-spi-bus-launcher binary on PATH.
    // SAFETY: getuid is always-safe in POSIX (returns the real UID).
    let uid: u32 = unsafe { libc::getuid() };
    let has_socket = {
        let path = format!("/run/user/{uid}/at-spi/bus");
        tokio::fs::metadata(&path).await.is_ok()
    };
    let has_launcher =
        which::which("at-spi-bus-launcher").is_ok() || which::which("at-spi2-registryd").is_ok();
    if !has_socket && !has_launcher {
        return None;
    }
    let os_tag = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "linux-wayland"
    } else if std::env::var_os("DISPLAY").is_some() {
        "linux-x11"
    } else {
        "linux-wayland" // best-effort default; the spec only requires one of the two
    };
    Some(DesktopDetection {
        os_tag,
        accessibility_backend: "at-spi",
    })
}

#[cfg(target_os = "macos")]
async fn detect_desktop() -> Option<DesktopDetection> {
    Some(DesktopDetection {
        os_tag: "macos",
        accessibility_backend: "nsaccessibility",
    })
}

#[cfg(target_os = "windows")]
async fn detect_desktop() -> Option<DesktopDetection> {
    Some(DesktopDetection {
        os_tag: "windows",
        accessibility_backend: "ui_automation",
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
async fn detect_desktop() -> Option<DesktopDetection> {
    None
}

fn appium_version_command() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("appium");
    // Its plugins are whatever the host installed.
    ah_proc_contain::server_secrets::scrub_tokio(&mut command);
    command.arg("--version");
    command
}

async fn detect_appium_version() -> Option<String> {
    if which::which("appium").is_err() {
        return None;
    }
    let command = appium_version_command();
    let out = super::tool_output(command, super::TOOL_COMMAND_TIMEOUT).await?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[async_trait]
impl Probe for DesktopAutomationProbe {
    fn id(&self) -> &str {
        "desktop-automation"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let Some(detection) = detect_desktop().await else {
            return Ok(None);
        };

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        attributes.insert(
            "os".to_string(),
            serde_json::Value::String(detection.os_tag.to_string()),
        );
        attributes.insert(
            "accessibility_backend".to_string(),
            serde_json::Value::String(detection.accessibility_backend.to_string()),
        );
        if let Some(v) = detect_appium_version().await {
            attributes.insert("appium_version".to_string(), serde_json::Value::String(v));
        }

        Ok(Some(FeatureDescriptor {
            name: (*canonical::DESKTOP_AUTOMATION).clone(),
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
    fn the_appium_probe_inherits_no_server_secret() {
        let command = appium_version_command();
        assert!(ah_proc_contain::server_secrets::command_is_scrubbed(
            command.as_std()
        ));
    }

    #[test]
    fn id_non_empty() {
        assert!(!DesktopAutomationProbe::default().id().is_empty());
    }

    #[tokio::test]
    async fn probe_does_not_panic_when_missing() {
        let _ = DesktopAutomationProbe::default().run().await.expect("probe must not error");
    }
}
