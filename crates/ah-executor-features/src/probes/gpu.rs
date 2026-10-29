// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GPU and compute-API detection (CUDA / ROCm / Metal).

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------
// CUDA (nvidia-smi)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct GpuCudaProbe;

struct CudaInfo {
    driver_version: Option<String>,
    devices: Vec<serde_json::Value>,
}

async fn read_cuda_info() -> Option<CudaInfo> {
    use tokio::process::Command;
    let mut command = Command::new("nvidia-smi");
    command.args([
        "--query-gpu=name,driver_version,memory.total",
        "--format=csv,noheader,nounits",
    ]);
    let out = super::tool_output(command, super::TOOL_COMMAND_TIMEOUT).await?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let mut driver_version = None;
    let mut devices: Vec<serde_json::Value> = Vec::new();
    for line in s.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
        if parts.len() < 3 {
            continue;
        }
        let name = parts[0];
        let driver = parts[1];
        let vram_mib: u64 = parts[2].parse().unwrap_or(0);
        driver_version = Some(driver.to_string());
        let mut device = serde_json::Map::new();
        device.insert(
            "vendor".to_string(),
            serde_json::Value::String("nvidia".into()),
        );
        device.insert(
            "model".to_string(),
            serde_json::Value::String(name.to_string()),
        );
        device.insert(
            "vram_bytes".to_string(),
            serde_json::Value::Number(serde_json::Number::from(vram_mib * 1024 * 1024)),
        );
        devices.push(serde_json::Value::Object(device));
    }
    if devices.is_empty() {
        return None;
    }
    Some(CudaInfo {
        driver_version,
        devices,
    })
}

#[async_trait]
impl Probe for GpuCudaProbe {
    fn id(&self) -> &str {
        "gpu-cuda"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if which::which("nvidia-smi").is_err() {
            return Ok(None);
        }
        let Some(info) = read_cuda_info().await else {
            return Ok(None);
        };
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = info.driver_version {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }
        attributes.insert(
            "devices".to_string(),
            serde_json::Value::Array(info.devices),
        );
        Ok(Some(FeatureDescriptor {
            name: (*canonical::GPU_CUDA).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// ROCm (rocm-smi)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct GpuRocmProbe;

async fn read_rocm_info() -> Option<CudaInfo> {
    use tokio::process::Command;
    let mut command = Command::new("rocm-smi");
    command.args(["--showproductname", "--showmeminfo", "vram", "--csv"]);
    let out = super::tool_output(command, super::TOOL_COMMAND_TIMEOUT).await?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let mut devices: Vec<serde_json::Value> = Vec::new();
    for line in s.lines().skip(1) {
        // skip CSV header
        let line = line.trim();
        if line.is_empty() || line.starts_with("====") {
            continue;
        }
        let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
        let model = parts.get(1).copied().unwrap_or("unknown");
        let vram_bytes: u64 = parts.get(2).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        let mut device = serde_json::Map::new();
        device.insert(
            "vendor".to_string(),
            serde_json::Value::String("amd".into()),
        );
        device.insert(
            "model".to_string(),
            serde_json::Value::String(model.to_string()),
        );
        device.insert(
            "vram_bytes".to_string(),
            serde_json::Value::Number(serde_json::Number::from(vram_bytes)),
        );
        devices.push(serde_json::Value::Object(device));
    }

    if devices.is_empty() {
        return None;
    }

    // Read driver version separately (best-effort)
    let mut driver_command = Command::new("rocm-smi");
    driver_command.args(["--showdriverversion", "--csv"]);
    let driver_out = super::tool_output(driver_command, super::TOOL_COMMAND_TIMEOUT).await;
    let driver_version = driver_out.and_then(|o| {
        if !o.status.success() {
            return None;
        }
        let s = String::from_utf8(o.stdout).ok()?;
        for line in s.lines().skip(1) {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with("====") {
                return line.split(',').nth(1).map(|s| s.trim().to_string());
            }
        }
        None
    });

    Some(CudaInfo {
        driver_version,
        devices,
    })
}

#[async_trait]
impl Probe for GpuRocmProbe {
    fn id(&self) -> &str {
        "gpu-rocm"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if which::which("rocm-smi").is_err() {
            return Ok(None);
        }
        let Some(info) = read_rocm_info().await else {
            return Ok(None);
        };
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = info.driver_version {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }
        attributes.insert(
            "devices".to_string(),
            serde_json::Value::Array(info.devices),
        );
        Ok(Some(FeatureDescriptor {
            name: (*canonical::GPU_ROCM).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// Metal (macOS, system-wide)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct GpuMetalProbe;

#[async_trait]
impl Probe for GpuMetalProbe {
    fn id(&self) -> &str {
        "gpu-metal"
    }

    fn applies_on_current_os(&self) -> bool {
        cfg!(target_os = "macos")
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if !cfg!(target_os = "macos") {
            return Ok(None);
        }
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = read_macos_product_version().await {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }
        Ok(Some(FeatureDescriptor {
            name: (*canonical::GPU_METAL).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

#[cfg(target_os = "macos")]
async fn read_macos_product_version() -> Option<String> {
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

#[cfg(not(target_os = "macos"))]
async fn read_macos_product_version() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_non_empty() {
        assert!(!GpuCudaProbe::default().id().is_empty());
        assert!(!GpuRocmProbe::default().id().is_empty());
        assert!(!GpuMetalProbe::default().id().is_empty());
    }

    #[test]
    fn metal_gated_to_macos() {
        assert_eq!(
            GpuMetalProbe::default().applies_on_current_os(),
            cfg!(target_os = "macos")
        );
    }

    #[tokio::test]
    async fn probes_do_not_panic_when_missing() {
        let _ = GpuCudaProbe::default().run().await.expect("cuda probe");
        let _ = GpuRocmProbe::default().run().await.expect("rocm probe");
        let _ = GpuMetalProbe::default().run().await.expect("metal probe");
    }
}
