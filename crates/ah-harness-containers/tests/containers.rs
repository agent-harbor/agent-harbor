// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Placeholder integration tests for container harness.
// These are runtime-skipping when docker/podman/incus are unavailable to keep CI stable.

use ah_container_runtime::{ImageSpec, NetworkSpec, Runtime, RuntimeKind};
use ah_harness_containers::ContainerHarness;
use std::process::Command;

/// Whether a container runtime CLI is installed, asked the same way the product
/// asks it.
///
/// This gate used to be its own `sh -c "command -v <bin>"` probe. On a host
/// without a POSIX shell that reports every runtime absent, so
/// `runtime_detects_missing_docker` below would take its "Docker is missing"
/// branch on a machine that has Docker — asserting the wrong thing entirely —
/// and the remaining tests would skip while reporting green. Delegating to
/// `ah_container_runtime` keeps the gate and the code under test in agreement
/// by construction.
fn has_runtime(kind: RuntimeKind) -> bool {
    ah_container_runtime::runtime_binary_available(kind)
}

/// Verifies that the runtime returns an error when Docker is not installed.
#[test]
fn runtime_detects_missing_docker() {
    if has_runtime(RuntimeKind::Docker) {
        // If docker is present we don't want to pull/build during unit tests.
        let _rt = Runtime::new(RuntimeKind::Docker);
        return;
    }
    let rt = Runtime::new(RuntimeKind::Docker);
    let image = ImageSpec {
        name: "alpine".into(),
        reference: "latest".into(),
        build_context: None,
        import_path: None,
    };
    let res = rt.ensure_image(&image);
    assert!(
        res.is_err(),
        "ensure_image should error when docker is missing"
    );
}

/// Verifies that NetworkSpec can be serialized to JSON and deserialized back correctly.
#[test]
fn network_spec_round_trip_type_checks() {
    let spec = NetworkSpec {
        name: "harbor0".into(),
        subnet_cidr: Some("10.77.0.0/24".into()),
        dns: vec!["1.1.1.1".into()],
        allow_egress: true,
        published_ports: vec![],
    };
    // Just ensure Debug/serde works; avoid runtime calls.
    let json = serde_json::to_string(&spec).unwrap();
    let round: NetworkSpec = serde_json::from_str(&json).unwrap();
    assert_eq!(round.name, spec.name);
}

/// Verifies that ContainerHarness::new() succeeds without actually launching containers.
#[test]
fn harness_new_constructs_without_launch() {
    let follower = ImageSpec {
        name: "alpine".into(),
        reference: "latest".into(),
        build_context: None,
        import_path: None,
    };
    let ap = follower.clone();
    let net = NetworkSpec {
        name: "harbor0".into(),
        subnet_cidr: None,
        dns: vec![],
        allow_egress: true,
        published_ports: vec![],
    };
    let harness = ContainerHarness::new(
        "demo",
        RuntimeKind::Docker,
        follower,
        ap,
        net,
        Vec::new(),
        &[],
    );
    assert!(harness.is_ok());
}

// ============================================================================
// Cleanup Configuration Tests
// ============================================================================

use ah_harness_containers::{CleanupConfig, CleanupResult, NetworkCleanupResult};
use std::time::Duration;

/// Verifies that CleanupConfig defaults are reasonable.
#[test]
fn cleanup_config_defaults() {
    let config = CleanupConfig::default();
    assert!(!config.cleanup_before);
    assert!(!config.no_cleanup_after);
    assert!(!config.force_cleanup);
    assert_eq!(config.stale_max_age, Duration::from_secs(3600));
    assert_eq!(config.container_prefix, "ah-");
    assert_eq!(config.network_prefix, "harbor");
}

/// Verifies that CleanupConfig builder methods work correctly.
#[test]
fn cleanup_config_builder() {
    let config = CleanupConfig::new()
        .with_cleanup_before()
        .with_no_cleanup_after()
        .with_force_cleanup()
        .with_stale_max_age(Duration::from_secs(1800))
        .with_container_prefix("test-")
        .with_network_prefix("testnet");

    assert!(config.cleanup_before);
    assert!(config.no_cleanup_after);
    assert!(config.force_cleanup);
    assert_eq!(config.stale_max_age, Duration::from_secs(1800));
    assert_eq!(config.container_prefix, "test-");
    assert_eq!(config.network_prefix, "testnet");
}

/// Verifies that CleanupConfig::for_ci() creates a suitable CI configuration.
#[test]
fn cleanup_config_for_ci() {
    let config = CleanupConfig::for_ci();
    assert!(config.cleanup_before);
    assert!(!config.no_cleanup_after);
    assert!(config.force_cleanup);
    assert_eq!(config.stale_max_age, Duration::from_secs(1800));
}

/// Verifies that CleanupConfig::for_debugging() creates a suitable debug configuration.
#[test]
fn cleanup_config_for_debugging() {
    let config = CleanupConfig::for_debugging();
    assert!(!config.cleanup_before);
    assert!(config.no_cleanup_after);
    assert!(!config.force_cleanup);
}

/// Verifies that CleanupResult tracks operations correctly.
#[test]
fn cleanup_result_tracking() {
    let mut result = CleanupResult::default();
    assert!(result.is_success());
    assert_eq!(result.total_processed(), 0);

    result.removed.push("container1".to_string());
    assert!(result.is_success());
    assert_eq!(result.total_processed(), 1);

    result.skipped.push("container2".to_string());
    assert!(result.is_success());
    assert_eq!(result.total_processed(), 2);

    result.failed.push(("container3".to_string(), "error".to_string()));
    assert!(!result.is_success());
    assert_eq!(result.total_processed(), 3);
}

/// Verifies that NetworkCleanupResult tracks operations correctly.
#[test]
fn network_cleanup_result_tracking() {
    let mut result = NetworkCleanupResult::default();
    assert!(result.is_success());

    result.removed.push("network1".to_string());
    assert!(result.is_success());

    result.failed.push(("network2".to_string(), "error".to_string()));
    assert!(!result.is_success());
}

/// Verifies that ContainerHarness::with_cleanup_config works without launching containers.
#[test]
fn harness_with_cleanup_config() {
    let follower = ImageSpec {
        name: "alpine".into(),
        reference: "latest".into(),
        build_context: None,
        import_path: None,
    };
    let ap = follower.clone();
    let net = NetworkSpec {
        name: "test-harbor0".into(),
        subnet_cidr: None,
        dns: vec![],
        allow_egress: true,
        published_ports: vec![],
    };

    let config = CleanupConfig::for_debugging();
    let harness = ContainerHarness::with_cleanup_config(
        "demo-cleanup",
        RuntimeKind::Docker,
        follower,
        ap,
        net,
        Vec::new(),
        &[],
        config.clone(),
    );

    assert!(harness.is_ok());
    let harness = harness.unwrap();
    assert_eq!(
        harness.cleanup_config().no_cleanup_after,
        config.no_cleanup_after
    );
}

// ============================================================================
// Integration Tests (gated by AH_CONTAINER_TESTS)
// ============================================================================

/// Verifies that list_containers works with Docker.
/// This test requires AH_CONTAINER_TESTS=1 and Docker to be available.
#[test]
fn integration_list_containers() {
    if std::env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
        return;
    }
    if !has_runtime(RuntimeKind::Docker) {
        return;
    }
    if !Command::new("docker")
        .args(["info"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return;
    }

    let runtime = Runtime::new(RuntimeKind::Docker);
    let containers = ah_harness_containers::list_containers_harness(&runtime, "ah-", true);
    // Should not fail, even if empty
    assert!(containers.is_ok());
}

/// Verifies that list_networks works with Docker.
/// This test requires AH_CONTAINER_TESTS=1 and Docker to be available.
#[test]
fn integration_list_networks() {
    if std::env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
        return;
    }
    if !has_runtime(RuntimeKind::Docker) {
        return;
    }
    if !Command::new("docker")
        .args(["info"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return;
    }

    let runtime = Runtime::new(RuntimeKind::Docker);
    let networks = ah_harness_containers::list_networks_harness(&runtime, None);
    // Should not fail, and should at least contain default networks
    assert!(networks.is_ok());
    let networks = networks.unwrap();
    // Docker always has at least "bridge", "host", "none" networks
    assert!(
        !networks.is_empty(),
        "expected at least some default networks"
    );
}

/// Verifies that cleanup_stale_containers doesn't fail on an empty container list.
/// This test requires AH_CONTAINER_TESTS=1 and Docker to be available.
#[test]
fn integration_cleanup_stale_empty() {
    if std::env::var("AH_CONTAINER_TESTS").unwrap_or_default() != "1" {
        return;
    }
    if !has_runtime(RuntimeKind::Docker) {
        return;
    }
    if !Command::new("docker")
        .args(["info"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        return;
    }

    let runtime = Runtime::new(RuntimeKind::Docker);
    // Use a unique prefix that's unlikely to match existing containers
    let result = ah_harness_containers::cleanup_stale_containers_harness(
        &runtime,
        "ah-test-unique-prefix-that-doesnt-exist-",
        Duration::from_secs(0),
    );
    assert!(result.is_ok());
    let result = result.unwrap();
    // Should succeed with nothing to clean
    assert!(result.is_success());
    assert_eq!(result.total_processed(), 0);
}
