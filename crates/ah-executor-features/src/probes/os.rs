// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OS identity probe.
//!
//! Always returns a feature describing the host OS. This is the only
//! universally-applicable probe and the integration test relies on it
//! to provide a stable baseline assertion across CI environments.
//!
//! Besides the family, architecture, kernel and version it reports the host's
//! size: `cpu_cores` (logical CPUs) and `memory_mib` (total physical memory,
//! MiB), as JSON numbers. A prepared compute order is verified when a machine
//! that size enrolls (`specs/Fleet-Balance/Compute-Remedies.md` § 7,
//! FBAL-AREQ9; `ah_rest_server::compute_orders::ExecutorFacts::from_hello`
//! reads them).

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
        let size = HostSize::read();
        if let Some(cores) = size.cpu_cores {
            attributes.insert("cpu_cores".to_string(), serde_json::Value::from(cores));
        }
        if let Some(memory_mib) = size.memory_mib {
            attributes.insert(
                "memory_mib".to_string(),
                serde_json::Value::from(memory_mib),
            );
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

/// The host's size as the operating system reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostSize {
    /// Logical CPUs (hardware threads) of the whole host, not of this
    /// process's affinity mask or cgroup quota.
    pub cpu_cores: Option<u64>,
    /// Total physical memory, in MiB: the usable memory the operating system
    /// reports (`MemTotal` of `/proc/meminfo` on Linux, `hw.memsize` on macOS,
    /// `ullTotalPhys` of `GlobalMemoryStatusEx` on Windows), which can be a
    /// few percent below what the machine is sold with.
    pub memory_mib: Option<u64>,
}

impl HostSize {
    /// Read the host's size through `sysinfo`, which uses those portable OS
    /// APIs on Linux, macOS and Windows
    /// (<https://docs.rs/sysinfo/0.32.1/sysinfo/struct.System.html>). The CPU
    /// count falls back to [`std::thread::available_parallelism`] when the
    /// CPU list cannot be read; a size that cannot be read is not reported.
    pub fn read() -> Self {
        use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
        let system = System::new_with_specifics(
            RefreshKind::new()
                .with_cpu(CpuRefreshKind::new())
                .with_memory(MemoryRefreshKind::new().with_ram()),
        );
        let listed = system.cpus().len();
        let cpu_cores = if listed > 0 {
            Some(listed)
        } else {
            std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get)
        };
        Self::from_counts(cpu_cores, system.total_memory())
    }

    /// The size of `cpus` logical CPUs and `memory_bytes` of memory; zero is
    /// "unknown".
    pub fn from_counts(cpus: Option<usize>, memory_bytes: u64) -> Self {
        Self {
            cpu_cores: cpus.and_then(|n| u64::try_from(n).ok()).filter(|n| *n > 0),
            memory_mib: Some(memory_bytes / (1024 * 1024)).filter(|mib| *mib > 0),
        }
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

    /// The probe reports this host's logical CPUs and total memory as JSON
    /// numbers, the values the OS itself gives (on Linux, `/proc/cpuinfo`'s
    /// processors and `/proc/meminfo`'s `MemTotal`).
    #[tokio::test]
    async fn reports_the_host_size() {
        let feature = OsProbe::default()
            .run()
            .await
            .expect("OS probe must not error")
            .expect("OS probe reports a feature on supported OSes");
        let cores = feature.attributes.get("cpu_cores").and_then(|v| v.as_u64());
        let memory = feature.attributes.get("memory_mib").and_then(|v| v.as_u64());
        let available = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
        assert!(
            cores.is_some_and(|cores| cores >= available),
            "cpu_cores {cores:?} below the {available} CPUs this process may use"
        );
        assert!(
            memory.is_some_and(|mib| mib >= 256),
            "memory_mib {memory:?} is not a host's memory"
        );
        #[cfg(target_os = "linux")]
        {
            let meminfo = std::fs::read_to_string("/proc/meminfo").expect("read /proc/meminfo");
            let total_kib: u64 = meminfo
                .lines()
                .find_map(|line| line.strip_prefix("MemTotal:"))
                .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
                .expect("MemTotal in /proc/meminfo");
            assert_eq!(memory, Some(total_kib / 1024), "MemTotal in MiB");
            let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").expect("read /proc/cpuinfo");
            let processors =
                cpuinfo.lines().filter(|line| line.starts_with("processor")).count() as u64;
            assert_eq!(cores, Some(processors), "the processors of /proc/cpuinfo");
        }
    }

    #[test]
    fn an_unreadable_size_is_not_reported() {
        assert_eq!(HostSize::from_counts(Some(0), 0), HostSize::default());
        assert_eq!(
            HostSize::from_counts(Some(8), 16 * 1024 * 1024 * 1024),
            HostSize {
                cpu_cores: Some(8),
                memory_mib: Some(16 * 1024)
            }
        );
    }
}
