// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Placeholder integration tests for container harness.
// These are runtime-skipping when docker/podman/incus are unavailable to keep CI stable.

use ah_container_runtime::{ImageSpec, NetworkSpec, Runtime, RuntimeKind};
use ah_harness_containers::ContainerHarness;
use std::process::Command;

fn has_binary(bin: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {bin}"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Verifies that the runtime returns an error when Docker is not installed.
#[test]
fn runtime_detects_missing_docker() {
    if has_binary("docker") {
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
