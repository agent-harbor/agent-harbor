// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OS identity probe.
//!
//! Always returns a feature describing the host OS. This is the only
//! universally-applicable probe and the integration test relies on it
//! to provide a stable baseline assertion across CI environments.

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

#[derive(Debug, Default)]
pub struct OsProbe;

#[async_trait]
impl Probe for OsProbe {
    fn id(&self) -> &str {
        "os"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let family = std::env::consts::OS; // "linux", "macos", "windows", ...
        let arch = std::env::consts::ARCH;

        let canonical_name: &LazyLock<FeatureName> = match family {
            "linux" => &canonical::OS_LINUX,
            "macos" => &canonical::OS_MACOS,
            "windows" => &canonical::OS_WINDOWS,
            _ => {
                // Unknown OS — skip (do not advertise a non-canonical name).
                return Ok(None);
            }
        };

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        attributes.insert(
            "family".to_string(),
            serde_json::Value::String(family.to_string()),
        );
        attributes.insert(
            "arch".to_string(),
            serde_json::Value::String(arch.to_string()),
        );

        // Best-effort kernel/version detection. On Unix we shell out to
        // `uname`; on Windows the `family` is enough for v1.
        if let Some(kernel) = read_uname_release().await {
            attributes.insert("kernel".to_string(), serde_json::Value::String(kernel));
        }
        if let Some(version) = read_os_version().await {
            attributes.insert("version".to_string(), serde_json::Value::String(version));
        }

        Ok(Some(FeatureDescriptor {
            name: (*canonical_name).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }

    fn timeout(&self) -> Duration {
        // The OS probe is essentially free; keep its timeout tight.
        Duration::from_secs(2)
    }
}

#[cfg(unix)]
async fn read_uname_release() -> Option<String> {
    use tokio::process::Command;
    let out = Command::new("uname").arg("-r").output().await.ok()?;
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

#[cfg(not(unix))]
async fn read_uname_release() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
async fn read_os_version() -> Option<String> {
    let data = tokio::fs::read_to_string("/etc/os-release").await.ok()?;
    for line in data.lines() {
        if let Some(rest) = line.strip_prefix("VERSION_ID=") {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

#[cfg(target_os = "macos")]
async fn read_os_version() -> Option<String> {
    use tokio::process::Command;
    let out = Command::new("sw_vers").arg("-productVersion").output().await.ok()?;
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

#[cfg(target_os = "windows")]
async fn read_os_version() -> Option<String> {
    // Try `ver` via cmd. Returns a line like "Microsoft Windows [Version 10.0.19045.0]".
    use tokio::process::Command;
    let out = Command::new("cmd").args(["/C", "ver"]).output().await.ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    Some(s.trim().to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
async fn read_os_version() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_is_stable() {
        assert_eq!(OsProbe::default().id(), "os");
    }

    #[tokio::test]
    async fn detects_host_os() {
        let probe = OsProbe::default();
        let result = probe.run().await.expect("OS probe must not error");
        let feature = result.expect("OS probe must always report a feature on supported OSes");
        let expected_name = match std::env::consts::OS {
            "linux" => "os.linux",
            "macos" => "os.macos",
            "windows" => "os.windows",
            other => panic!("unsupported test host OS: {other}"),
        };
        assert_eq!(feature.name.as_str(), expected_name);
        assert_eq!(
            feature.attributes.get("family").and_then(|v| v.as_str()).unwrap_or(""),
            std::env::consts::OS
        );
        assert!(feature.attributes.contains_key("arch"));
    }
}
