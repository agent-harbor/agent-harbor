// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Virtual-machine backend detection.
//!
//! Each VM backend has its own probe; gates ensure backends that can't
//! exist on the host OS skip cleanly without attempting any IO.

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------
// KVM (Linux)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct VmKvmProbe;

#[async_trait]
impl Probe for VmKvmProbe {
    fn id(&self) -> &str {
        "vm-kvm"
    }

    fn applies_on_current_os(&self) -> bool {
        cfg!(target_os = "linux")
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if !cfg!(target_os = "linux") {
            return Ok(None);
        }
        if tokio::fs::metadata("/dev/kvm").await.is_err() {
            return Ok(None);
        }

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();

        if let Ok(kernel) = tokio::process::Command::new("uname").arg("-r").output().await {
            if kernel.status.success() {
                if let Ok(s) = String::from_utf8(kernel.stdout) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        attributes.insert(
                            "kernel_min".to_string(),
                            serde_json::Value::String(trimmed.to_string()),
                        );
                    }
                }
            }
        }

        let nested = read_nested_flag().await;
        attributes.insert("nested_virt".to_string(), serde_json::Value::Bool(nested));

        // Health: if /dev/kvm exists but is not readable, mark Degraded
        // (KVM acceleration won't work without read access for the
        // process's UID).
        let health = match tokio::fs::File::open("/dev/kvm").await {
            Ok(_) => FeatureHealth::Available,
            Err(e) => FeatureHealth::Degraded {
                reason: format!("/dev/kvm not readable: {e}"),
            },
        };

        Ok(Some(FeatureDescriptor {
            name: (*canonical::VM_KVM).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health,
        }))
    }
}

async fn read_nested_flag() -> bool {
    for path in &[
        "/sys/module/kvm_intel/parameters/nested",
        "/sys/module/kvm_amd/parameters/nested",
    ] {
        if let Ok(data) = tokio::fs::read_to_string(path).await {
            let trimmed = data.trim();
            if trimmed == "Y" || trimmed == "1" {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------------
// Apple Virtualization.framework (macOS)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct VmAppleVirtualizationProbe;

#[async_trait]
impl Probe for VmAppleVirtualizationProbe {
    fn id(&self) -> &str {
        "vm-apple-virtualization"
    }

    fn applies_on_current_os(&self) -> bool {
        cfg!(target_os = "macos")
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if !cfg!(target_os = "macos") {
            return Ok(None);
        }
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x86_64"
        };
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        attributes.insert(
            "arch".to_string(),
            serde_json::Value::String(arch.to_string()),
        );
        Ok(Some(FeatureDescriptor {
            name: (*canonical::VM_APPLE_VIRTUALIZATION).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// Hyper-V (Windows)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct VmHypervProbe;

#[async_trait]
impl Probe for VmHypervProbe {
    fn id(&self) -> &str {
        "vm-hyperv"
    }

    fn applies_on_current_os(&self) -> bool {
        cfg!(target_os = "windows")
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if !cfg!(target_os = "windows") {
            return Ok(None);
        }
        // Detection on Windows: presence of vmcompute service binary.
        let has_vmcompute = which::which("vmcompute.exe").is_ok();
        if !has_vmcompute {
            // Fall back to PowerShell query.
            use tokio::process::Command;
            let out = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    "(Get-WindowsOptionalFeature -Online -FeatureName Microsoft-Hyper-V-All).State",
                ])
                .output()
                .await;
            let enabled = matches!(out, Ok(o)
                if o.status.success() && String::from_utf8_lossy(&o.stdout).contains("Enabled"));
            if !enabled {
                return Ok(None);
            }
        }
        let attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        Ok(Some(FeatureDescriptor {
            name: (*canonical::VM_HYPERV).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// WSL2 (Windows)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct VmWsl2Probe;

#[async_trait]
impl Probe for VmWsl2Probe {
    fn id(&self) -> &str {
        "vm-wsl2"
    }

    fn applies_on_current_os(&self) -> bool {
        cfg!(target_os = "windows")
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if !cfg!(target_os = "windows") {
            return Ok(None);
        }
        use tokio::process::Command;
        let status = Command::new("wsl").arg("--status").output().await;
        let ok = matches!(&status, Ok(o) if o.status.success());
        if !ok {
            return Ok(None);
        }

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Ok(out) = Command::new("wsl").arg("--list").arg("--quiet").output().await {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).to_string();
                let distros: Vec<serde_json::Value> = s
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .map(serde_json::Value::String)
                    .collect();
                if !distros.is_empty() {
                    attributes.insert("distros".to_string(), serde_json::Value::Array(distros));
                }
            }
        }

        Ok(Some(FeatureDescriptor {
            name: (*canonical::VM_WSL2).clone(),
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
    fn ids_non_empty() {
        assert!(!VmKvmProbe::default().id().is_empty());
        assert!(!VmAppleVirtualizationProbe::default().id().is_empty());
        assert!(!VmHypervProbe::default().id().is_empty());
        assert!(!VmWsl2Probe::default().id().is_empty());
    }

    #[test]
    fn platform_gates_are_correct() {
        assert_eq!(
            VmKvmProbe::default().applies_on_current_os(),
            cfg!(target_os = "linux")
        );
        assert_eq!(
            VmAppleVirtualizationProbe::default().applies_on_current_os(),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            VmHypervProbe::default().applies_on_current_os(),
            cfg!(target_os = "windows")
        );
        assert_eq!(
            VmWsl2Probe::default().applies_on_current_os(),
            cfg!(target_os = "windows")
        );
    }

    #[tokio::test]
    async fn kvm_probe_does_not_advertise_when_skipped() {
        let probe = VmKvmProbe::default();
        // On non-Linux hosts the probe must Ok(None); on Linux it may
        // return Some or None depending on /dev/kvm presence — but it
        // must not error.
        let _ = probe.run().await.expect("kvm probe must not error");
    }

    #[tokio::test]
    #[cfg(not(target_os = "linux"))]
    async fn kvm_skipped_on_non_linux() {
        let probe = VmKvmProbe::default();
        assert!(!probe.applies_on_current_os());
        assert!(probe.run().await.unwrap().is_none());
    }

    #[tokio::test]
    #[cfg(not(target_os = "macos"))]
    async fn apple_virtualization_skipped_on_non_macos() {
        let probe = VmAppleVirtualizationProbe::default();
        assert!(!probe.applies_on_current_os());
        assert!(probe.run().await.unwrap().is_none());
    }

    #[tokio::test]
    #[cfg(not(target_os = "windows"))]
    async fn hyperv_skipped_on_non_windows() {
        let probe = VmHypervProbe::default();
        assert!(!probe.applies_on_current_os());
        assert!(probe.run().await.unwrap().is_none());
    }

    #[tokio::test]
    #[cfg(not(target_os = "windows"))]
    async fn wsl2_skipped_on_non_windows() {
        let probe = VmWsl2Probe::default();
        assert!(!probe.applies_on_current_os());
        assert!(probe.run().await.unwrap().is_none());
    }
}
