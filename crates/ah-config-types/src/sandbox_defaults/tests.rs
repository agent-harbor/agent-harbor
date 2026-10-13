// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-relative default resolution, on hosts given as values: no mocks are
//! needed, because the resolution is a pure function of the capacity. The one
//! filesystem-reading helper (`cgroup_memory_limit`) runs against a real
//! directory tree shaped like cgroupfs.

use super::*;
use crate::sandbox::{SandboxLimits, stable_test_sandbox_config, stable_test_sandbox_limits};

const GIB: u64 = 1024 * 1024 * 1024;

fn host(cpus: u32, memory: u64) -> SandboxHostCapacity {
    SandboxHostCapacity {
        available_cpus: Some(cpus),
        physical_memory_bytes: Some(memory),
    }
}

/// The incident host: 24 CPUs, 128 GiB. Nothing configured, so every resource
/// default is host-relative and no CPU quota is set.
#[test]
fn test_resolved_defaults_on_a_host_with_n_cpus_and_m_bytes() {
    let resolved = resolve_sandbox_config_for_host(SandboxConfig::default(), &host(24, 128 * GIB));
    let limits = resolved.limits.as_ref().expect("limits resolved");
    assert_eq!(
        limits.cpu_max, None,
        "no default cpu.max quota: a quota idles cores a build could use"
    );
    assert_eq!(limits.pids_max, Some(24 * PIDS_PER_CPU));
    let memory_max = 128 * GIB * 8 / 10;
    assert_eq!(
        limits.memory_max.as_deref(),
        Some(memory_max.to_string().as_str())
    );
    assert_eq!(limits.memory_high, None);
    assert_eq!(limits.io_max, None);
    assert_eq!(
        resolved.tmpfs_size.as_deref(),
        Some((memory_max / 2).to_string().as_str()),
        "/tmp is half of the sandbox's memory budget, not 256m"
    );
    resolved.validate().expect("resolved defaults validate");

    // The same resolution on a small host scales down, with the floors.
    let small = resolve_host_resources(ConfiguredResources::default(), &host(2, 8 * GIB));
    assert_eq!(small.pids_max, MIN_DEFAULT_PIDS_MAX);
    assert_eq!(small.memory_max, 8 * GIB * 8 / 10);
    assert_eq!(small.tmpfs_size, 8 * GIB * 8 / 10 / 2);
}

/// Every explicit value wins, and `stable_test_sandbox_limits()` resolves to
/// itself.
#[test]
fn test_explicit_values_are_preserved() {
    let explicit = SandboxConfig {
        tmpfs_size: Some("512m".to_string()),
        limits: Some(SandboxLimits {
            pids_max: Some(300),
            memory_max: Some("4G".to_string()),
            memory_high: Some("3G".to_string()),
            cpu_max: Some("80000 100000".to_string()),
            io_max: None,
        }),
        ..SandboxConfig::default()
    };
    let resolved = resolve_sandbox_config_for_host(explicit.clone(), &host(24, 128 * GIB));
    assert_eq!(resolved, explicit);

    let fixture = stable_test_sandbox_config();
    assert_eq!(
        resolve_sandbox_config_for_host(fixture.clone(), &host(24, 128 * GIB)),
        fixture
    );
    assert_eq!(fixture.limits, Some(stable_test_sandbox_limits()));

    // A partially configured section keeps its keys; only the rest resolve.
    // The tmpfs default follows the explicit memory-max.
    let partial = SandboxConfig {
        limits: Some(SandboxLimits {
            memory_max: Some("4G".to_string()),
            ..SandboxLimits::default()
        }),
        ..SandboxConfig::default()
    };
    let resolved = resolve_sandbox_config_for_host(partial, &host(24, 128 * GIB));
    let limits = resolved.limits.as_ref().expect("limits");
    assert_eq!(limits.memory_max.as_deref(), Some("4G"));
    assert_eq!(limits.pids_max, Some(24 * PIDS_PER_CPU));
    assert_eq!(limits.cpu_max, None);
    assert_eq!(
        resolved.tmpfs_size.as_deref(),
        Some((2 * GIB).to_string().as_str())
    );
}

/// An explicit memory-high above the host default raises the default
/// memory-max, so the resolved section still validates.
#[test]
fn test_explicit_memory_high_raises_the_default_memory_max() {
    let resolved = resolve_host_resources(
        ConfiguredResources {
            memory_high: Some(10 * GIB),
            ..ConfiguredResources::default()
        },
        &host(4, 8 * GIB),
    );
    assert_eq!(resolved.memory_max, 10 * GIB);
    assert_eq!(resolved.memory_high, Some(10 * GIB));
}

/// An unknown host gets bounded fallbacks, never an unlimited sandbox, and a
/// tiny memory budget never yields `tmpfs-size = 0` (which would disable `/tmp`
/// isolation).
#[test]
fn test_unknown_and_tiny_hosts_get_bounded_values() {
    let unknown = resolve_host_resources(
        ConfiguredResources::default(),
        &SandboxHostCapacity::UNKNOWN,
    );
    assert_eq!(unknown.pids_max, MIN_DEFAULT_PIDS_MAX);
    assert_eq!(unknown.memory_max, FALLBACK_MEMORY_MAX_BYTES);
    assert_eq!(unknown.tmpfs_size, FALLBACK_MEMORY_MAX_BYTES / 2);

    let zero = resolve_host_resources(ConfiguredResources::default(), &host(0, 0));
    assert_eq!(zero.pids_max, MIN_DEFAULT_PIDS_MAX);
    assert_eq!(zero.memory_max, FALLBACK_MEMORY_MAX_BYTES);

    let tiny = resolve_host_resources(ConfiguredResources::default(), &host(1, 1));
    assert_eq!(tiny.memory_max, 1);
    assert_eq!(tiny.tmpfs_size, MIN_DEFAULT_TMPFS_BYTES);

    let disabled = resolve_host_resources(
        ConfiguredResources {
            tmpfs_size: Some(0),
            ..ConfiguredResources::default()
        },
        &host(1, GIB),
    );
    assert_eq!(
        disabled.tmpfs_size, 0,
        "an explicit 0 still disables /tmp isolation"
    );

    let huge = resolve_host_resources(ConfiguredResources::default(), &host(u32::MAX, u64::MAX));
    assert_eq!(huge.pids_max, u32::MAX);
    assert_eq!(u128::from(huge.memory_max), u128::from(u64::MAX) * 80 / 100);
}

/// An explicit value that does not parse is left for validation to report,
/// and no default is derived from it.
#[test]
fn test_unparsable_explicit_values_are_left_for_validation() {
    let config = SandboxConfig {
        limits: Some(SandboxLimits {
            memory_max: Some("lots".to_string()),
            ..SandboxLimits::default()
        }),
        ..SandboxConfig::default()
    };
    let resolved = resolve_sandbox_config_for_host(config, &host(4, 8 * GIB));
    assert_eq!(
        resolved.limits.as_ref().and_then(|l| l.memory_max.as_deref()),
        Some("lots")
    );
    assert_eq!(resolved.tmpfs_size, None);
    assert!(resolved.validate().is_err());
}

/// The launcher's memory is bounded by every ancestor cgroup's `memory.max`;
/// `max` and missing files are unlimited.
#[test]
fn test_cgroup_memory_limit_is_the_lowest_ancestor_limit() {
    let root = tempfile::tempdir().expect("tempdir");
    let leaf = root.path().join("user.slice/user@1000.service/app.slice/agent.scope");
    std::fs::create_dir_all(&leaf).expect("cgroup tree");
    std::fs::write(root.path().join("user.slice/memory.max"), "max\n").expect("write");
    std::fs::write(
        root.path().join("user.slice/user@1000.service/memory.max"),
        format!("{}\n", 16 * GIB),
    )
    .expect("write");
    std::fs::write(leaf.join("memory.max"), format!("{}\n", 32 * GIB)).expect("write");

    let membership = "0::/user.slice/user@1000.service/app.slice/agent.scope\n";
    assert_eq!(cgroup_memory_limit(root.path(), membership), Some(16 * GIB));
    assert_eq!(cgroup_memory_limit(root.path(), "0::/user.slice\n"), None);
    assert_eq!(cgroup_memory_limit(root.path(), "1:name=systemd:/\n"), None);
}

/// Detection on the machine running the test reports a capacity.
#[test]
#[cfg(target_os = "linux")]
fn test_detect_reports_the_running_host() {
    let capacity = SandboxHostCapacity::detect();
    assert!(capacity.available_cpus.is_some_and(|n| n >= 1));
    assert!(capacity.physical_memory_bytes.is_some_and(|m| m > 0));
}
