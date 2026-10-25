// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production sandbox default resolution.
//!
//! The public REST contract intentionally keeps omitted sandbox policy fields as
//! `None`. The daemon resolves production defaults when a sandboxed task is
//! created, using the executor host capacity available at that point. The
//! resource keys (`limits.*`, `tmpfs-size`) are resolved by
//! [`ah_config_types::sandbox_defaults`], the same function the local CLI
//! launch paths use (`specs/Configuration.md` § Host-relative resource
//! defaults).

pub use ah_config_types::sandbox_defaults::SandboxHostCapacity;
use ah_config_types::sandbox_defaults::resolve_sandbox_config_for_host;
use ah_rest_api_contract::{SandboxConfig, SandboxMode};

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
        SandboxHostCapacity::detect()
    }
}

/// Resolve production sandbox defaults against a concrete host capacity.
///
/// Explicit request fields are preserved. Omitted policy toggles get their
/// documented defaults; omitted resource keys are resolved from the host
/// capacity by the shared host-relative policy.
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
    config.allow_escape.get_or_insert(true);

    resolve_sandbox_config_for_host(config, &capacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SandboxLimits;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn host(cpus: u32, memory: u64) -> SandboxHostCapacity {
        SandboxHostCapacity {
            available_cpus: Some(cpus),
            physical_memory_bytes: Some(memory),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_defaults_are_resolved_lazily_from_host_capacity() {
        let resolved =
            resolve_sandbox_defaults_for_host(SandboxConfig::default(), host(24, 10 * GIB));

        assert_eq!(resolved.mode, Some(SandboxMode::Dynamic));
        assert_eq!(resolved.debug, Some(true));
        assert_eq!(resolved.allow_network, Some(false));
        assert_eq!(resolved.containers, Some(true));
        assert_eq!(resolved.vm, Some(true));
        assert_eq!(resolved.allow_kvm, Some(true));
        let limits = resolved.limits.as_ref().expect("resolved limits");
        assert_eq!(limits.memory_max.as_deref(), Some("8589934592"));
        assert_eq!(limits.memory_high, None);
        assert_eq!(limits.cpu_max, None, "no default CPU quota");
        assert_eq!(limits.pids_max, Some(24 * 256));
        assert_eq!(resolved.tmpfs_size.as_deref(), Some("4294967296"));

        let unknown = resolve_sandbox_defaults_for_host(
            SandboxConfig::default(),
            SandboxHostCapacity::UNKNOWN,
        );
        let unknown_limits = unknown.limits.as_ref().expect("unknown capacity limits");
        assert_eq!(
            unknown_limits.memory_max.as_deref(),
            Some("2147483648"),
            "unknown capacity should use the secure fallback max"
        );
        assert_eq!(unknown_limits.pids_max, Some(1024));

        let explicit = SandboxConfig {
            debug: Some(false),
            containers: Some(false),
            vm: Some(false),
            allow_kvm: Some(false),
            tmpfs_size: Some("256m".to_string()),
            limits: Some(SandboxLimits {
                pids_max: Some(777),
                memory_max: Some("4G".to_string()),
                memory_high: Some("2G".to_string()),
                cpu_max: Some("40000 100000".to_string()),
                io_max: None,
            }),
            ..SandboxConfig::default()
        };
        let resolved_explicit =
            resolve_sandbox_defaults_for_host(explicit.clone(), host(24, 10 * GIB));

        assert_eq!(resolved_explicit.debug, Some(false));
        assert_eq!(resolved_explicit.containers, Some(false));
        assert_eq!(resolved_explicit.vm, Some(false));
        assert_eq!(resolved_explicit.allow_kvm, Some(false));
        assert_eq!(resolved_explicit.tmpfs_size, explicit.tmpfs_size);
        assert_eq!(resolved_explicit.limits, explicit.limits);
    }
}
