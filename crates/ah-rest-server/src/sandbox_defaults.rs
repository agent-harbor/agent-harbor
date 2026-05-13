// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production sandbox default resolution.
//!
//! The public REST contract intentionally keeps omitted sandbox policy fields as
//! `None`. The daemon resolves production defaults when a sandboxed task is
//! created, using the executor host capacity available at that point.

use ah_rest_api_contract::{SandboxConfig, SandboxLimits, SandboxMode};

const DEFAULT_MEMORY_MAX_PERCENT: u128 = 80;
const FALLBACK_MEMORY_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const FALLBACK_MEMORY_HIGH_BYTES: u64 = FALLBACK_MEMORY_MAX_BYTES / 2;

/// Host capacity used when resolving sandbox defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxHostCapacity {
    /// Physical memory available on the executor host, in bytes.
    pub physical_memory_bytes: Option<u64>,
}

/// Provides executor-host capacity for sandbox policy resolution.
pub trait SandboxHostCapacityProvider: Send + Sync {
    /// Return the current host capacity snapshot.
    fn host_capacity(&self) -> SandboxHostCapacity;
}

/// Capacity provider for the local daemon host.
#[derive(Debug, Default)]
pub struct SystemSandboxHostCapacityProvider;

impl SandboxHostCapacityProvider for SystemSandboxHostCapacityProvider {
    fn host_capacity(&self) -> SandboxHostCapacity {
        SandboxHostCapacity {
            physical_memory_bytes: detect_physical_memory_bytes(),
        }
    }
}

/// Resolve production sandbox defaults against a concrete host capacity.
///
/// Explicit request fields are preserved. Omitted memory limits are resolved
/// from the host capacity here rather than in the shared public contract.
pub fn resolve_sandbox_defaults_for_host(
    mut config: SandboxConfig,
    capacity: SandboxHostCapacity,
) -> SandboxConfig {
    config.mode.get_or_insert(SandboxMode::Dynamic);
    config.debug.get_or_insert(true);
    config.allow_network.get_or_insert(false);
    config.containers.get_or_insert(true);

    let vm_enabled = config.vm.unwrap_or(true);
    config.vm.get_or_insert(true);
    config.allow_kvm.get_or_insert(vm_enabled);
    config.tmpfs_size.get_or_insert_with(|| "256m".to_string());
    config.allow_escape.get_or_insert(true);

    let mut limits = config.limits.clone().unwrap_or_default();
    if limits.memory_max.is_none() {
        limits.memory_max = Some(format_bytes(default_memory_max_bytes(capacity)));
    }
    if limits.memory_high.is_none() {
        limits.memory_high = Some(format_bytes(default_memory_high_bytes(&limits)));
    }
    config.limits = Some(limits);

    config
}

fn default_memory_max_bytes(capacity: SandboxHostCapacity) -> u64 {
    let Some(host_memory) = capacity.physical_memory_bytes.filter(|bytes| *bytes > 0) else {
        return FALLBACK_MEMORY_MAX_BYTES;
    };

    let computed = (u128::from(host_memory) * DEFAULT_MEMORY_MAX_PERCENT) / 100;
    let clamped = computed.clamp(1, u128::from(u64::MAX));
    u64::try_from(clamped).unwrap_or(u64::MAX)
}

fn default_memory_high_bytes(limits: &SandboxLimits) -> u64 {
    let Some(memory_max) = limits.memory_max.as_deref() else {
        return FALLBACK_MEMORY_HIGH_BYTES;
    };

    match parse_size_bytes(memory_max) {
        Some(0) => 0,
        Some(bytes) => (bytes / 2).max(1),
        None => FALLBACK_MEMORY_HIGH_BYTES,
    }
}

fn parse_size_bytes(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lowercase = trimmed.to_ascii_lowercase();
    let (number, multiplier): (&str, u128) = if lowercase.ends_with('g') {
        (&trimmed[..trimmed.len() - 1], 1024 * 1024 * 1024)
    } else if lowercase.ends_with('m') {
        (&trimmed[..trimmed.len() - 1], 1024 * 1024)
    } else if lowercase.ends_with('k') {
        (&trimmed[..trimmed.len() - 1], 1024)
    } else {
        (trimmed, 1)
    };

    let parsed = number.parse::<u128>().ok()?;
    let bytes = parsed.checked_mul(multiplier)?;
    u64::try_from(bytes).ok()
}

fn format_bytes(bytes: u64) -> String {
    bytes.to_string()
}

fn detect_physical_memory_bytes() -> Option<u64> {
    detect_physical_memory_bytes_platform()
}

#[cfg(target_os = "linux")]
fn detect_physical_memory_bytes_platform() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mem_total = meminfo.lines().find(|line| line.starts_with("MemTotal:"))?;
    let kib = mem_total.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    kib.checked_mul(1024)
}

#[cfg(target_os = "macos")]
fn detect_physical_memory_bytes_platform() -> Option<u64> {
    let name = std::ffi::CString::new("hw.memsize").ok()?;
    let mut value: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && value > 0).then_some(value)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn detect_physical_memory_bytes_platform() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn test_sandbox_defaults_are_resolved_lazily_from_host_capacity() {
        let resolved = resolve_sandbox_defaults_for_host(
            SandboxConfig::default(),
            SandboxHostCapacity {
                physical_memory_bytes: Some(10 * GIB),
            },
        );

        assert_eq!(resolved.mode, Some(SandboxMode::Dynamic));
        assert_eq!(resolved.debug, Some(true));
        assert_eq!(resolved.allow_network, Some(false));
        assert_eq!(resolved.containers, Some(true));
        assert_eq!(resolved.vm, Some(true));
        assert_eq!(resolved.allow_kvm, Some(true));
        let limits = resolved.limits.as_ref().expect("resolved limits");
        assert_eq!(limits.memory_max.as_deref(), Some("8589934592"));
        assert_eq!(limits.memory_high.as_deref(), Some("4294967296"));

        let unknown = resolve_sandbox_defaults_for_host(
            SandboxConfig::default(),
            SandboxHostCapacity {
                physical_memory_bytes: None,
            },
        );
        let unknown_limits = unknown.limits.as_ref().expect("unknown capacity limits");
        assert_eq!(
            unknown_limits.memory_max.as_deref(),
            Some("2147483648"),
            "unknown capacity should use the secure fallback max"
        );
        assert_eq!(
            unknown_limits.memory_high.as_deref(),
            Some("1073741824"),
            "unknown capacity should use the secure fallback high watermark"
        );

        let zero = resolve_sandbox_defaults_for_host(
            SandboxConfig::default(),
            SandboxHostCapacity {
                physical_memory_bytes: Some(0),
            },
        );
        assert_eq!(
            zero.limits.as_ref().and_then(|limits| limits.memory_max.as_deref()),
            Some("2147483648")
        );

        let tiny = resolve_sandbox_defaults_for_host(
            SandboxConfig::default(),
            SandboxHostCapacity {
                physical_memory_bytes: Some(1),
            },
        );
        let tiny_limits = tiny.limits.as_ref().expect("tiny capacity limits");
        assert_eq!(tiny_limits.memory_max.as_deref(), Some("1"));
        assert_eq!(tiny_limits.memory_high.as_deref(), Some("1"));

        let explicit = SandboxConfig {
            debug: Some(false),
            containers: Some(false),
            vm: Some(false),
            allow_kvm: Some(false),
            limits: Some(SandboxLimits {
                memory_max: Some("4G".to_string()),
                memory_high: Some("2G".to_string()),
                ..SandboxLimits::default()
            }),
            ..SandboxConfig::default()
        };
        let explicit = resolve_sandbox_defaults_for_host(
            explicit,
            SandboxHostCapacity {
                physical_memory_bytes: Some(10 * GIB),
            },
        );

        assert_eq!(explicit.debug, Some(false));
        assert_eq!(explicit.containers, Some(false));
        assert_eq!(explicit.vm, Some(false));
        assert_eq!(explicit.allow_kvm, Some(false));
        let explicit_limits = explicit.limits.as_ref().expect("explicit limits");
        assert_eq!(explicit_limits.memory_max.as_deref(), Some("4G"));
        assert_eq!(explicit_limits.memory_high.as_deref(), Some("2G"));

        let explicit_max_only = SandboxConfig {
            limits: Some(SandboxLimits {
                memory_max: Some("4G".to_string()),
                memory_high: None,
                ..SandboxLimits::default()
            }),
            ..SandboxConfig::default()
        };
        let explicit_max_only = resolve_sandbox_defaults_for_host(
            explicit_max_only,
            SandboxHostCapacity {
                physical_memory_bytes: Some(10 * GIB),
            },
        );
        let explicit_max_only_limits =
            explicit_max_only.limits.as_ref().expect("explicit max-only limits");
        assert_eq!(explicit_max_only_limits.memory_max.as_deref(), Some("4G"));
        assert_eq!(
            explicit_max_only_limits.memory_high.as_deref(),
            Some("2147483648")
        );
    }
}
