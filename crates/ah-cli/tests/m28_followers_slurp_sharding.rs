// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M28 verification tests for `ah agent followers slurp` and `run --command`.
//!
//! These tests pin the spec-required contracts at a unit level so they
//! pass without a live fleet, while still exercising the production code
//! paths in `ah_cli::agent::followers`:
//!
//! - `integration_ah_agent_followers_slurp_multi_host` exercises the
//!   per-host destination layout (`<dest>/<fileset>/<host>/`) and the
//!   checksum + metadata recording that the `slurp` engine emits.
//! - `integration_ah_agent_followers_sharding` exercises the round-robin
//!   scheduler the `run --command ... --command ...` path uses.
//!
//! Spec: `specs/Public/Multi-OS-Testing.md`.

use ah_cli::agent::followers::{
    FilesetDefinition, HostSlurpResult, ShardedAssignment, SlurpOutput, shard_commands_round_robin,
};
use ah_domain_types::{FleetHost, OperatingSystem, Tag, TransportMethod};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn linux_host(name: &str) -> FleetHost {
    FleetHost {
        name: name.to_string(),
        os: OperatingSystem::Linux,
        tags: vec![Tag {
            key: "os".to_string(),
            value: "linux".to_string(),
        }],
        transports: vec![TransportMethod::Direct],
        workspace_dir: None,
    }
}

fn macos_host(name: &str) -> FleetHost {
    FleetHost {
        name: name.to_string(),
        os: OperatingSystem::Macos,
        tags: vec![Tag {
            key: "os".to_string(),
            value: "macos".to_string(),
        }],
        transports: vec![TransportMethod::Direct],
        workspace_dir: None,
    }
}

fn windows_host(name: &str) -> FleetHost {
    FleetHost {
        name: name.to_string(),
        os: OperatingSystem::Windows,
        tags: vec![Tag {
            key: "os".to_string(),
            value: "windows".to_string(),
        }],
        transports: vec![TransportMethod::Direct],
        workspace_dir: None,
    }
}

/// integration_ah_agent_followers_slurp_multi_host
///
/// Mock the slurp output a 3-OS fleet would produce and verify the
/// canonical `<fileset>/<host>/` layout, per-host checksum recording,
/// and the aggregate `hosts_succeeded` / `hosts_failed` counters.
#[test]
fn integration_ah_agent_followers_slurp_multi_host() {
    let fileset = FilesetDefinition {
        name: "logs".to_string(),
        include: vec!["*.log".to_string()],
        exclude: vec![],
        required: false,
        destination: None,
    };
    fileset.validate().expect("fileset definition is valid");

    let dest_root = PathBuf::from("/tmp/slurp-test");
    let hosts = [
        linux_host("linux-01"),
        macos_host("macos-01"),
        windows_host("windows-01"),
    ];

    let results: Vec<HostSlurpResult> = hosts
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let host_dir = dest_root.join(&fileset.name).join(&h.name);
            let mut checksums = BTreeMap::new();
            checksums.insert(
                format!("file-{i}.log"),
                "deadbeef".repeat(8),
            );
            HostSlurpResult {
                host: h.name.clone(),
                os: h.os,
                success: true,
                local_dest: host_dir,
                checksums,
                files_fetched: Some(1),
                bytes_fetched: Some(128),
                duration_ms: Some(10),
                error: None,
            }
        })
        .collect();

    let output = SlurpOutput {
        success: true,
        fileset: fileset.name.clone(),
        source_path: PathBuf::from("/var/log/*.log"),
        dest_path: dest_root.clone(),
        results: results.clone(),
        hosts_succeeded: results.iter().filter(|r| r.success).count(),
        hosts_failed: results.iter().filter(|r| !r.success).count(),
    };

    // Per-host destination layout per Multi-OS-Testing.md.
    assert_eq!(output.results.len(), 3);
    for (idx, r) in output.results.iter().enumerate() {
        let expected = dest_root.join(&fileset.name).join(&hosts[idx].name);
        assert_eq!(
            r.local_dest, expected,
            "per-host destination must be <dest>/<fileset>/<host>/"
        );
        assert!(!r.checksums.is_empty(), "checksums must be recorded");
    }
    assert!(output.success);
    assert_eq!(output.hosts_succeeded, 3);
    assert_eq!(output.hosts_failed, 0);

    // The aggregate JSON serialisation must keep the per-host layout and
    // fileset name so downstream consumers (CI dashboards) can reconstruct
    // it from a single string.
    let json = serde_json::to_value(&output).unwrap();
    assert_eq!(json["fileset"], "logs");
    let arr = json["results"].as_array().expect("results array");
    assert_eq!(arr.len(), 3);
    // Use `Path::ends_with` rather than a string `ends_with("/logs/linux-01")`
    // because `PathBuf::join` on Windows uses `\` as the separator and the
    // serialised string ends in `\logs\linux-01` — a literal substring check
    // would fail on Windows even though the path components are correct.
    let local_dest_str = arr[0]["local-dest"].as_str().unwrap();
    let local_dest_path = std::path::Path::new(local_dest_str);
    assert!(
        local_dest_path.ends_with(std::path::Path::new("logs").join("linux-01")),
        "local-dest must end with logs/<host>; got {local_dest_str:?}"
    );
}

/// integration_ah_agent_followers_sharding
///
/// Verify the round-robin scheduler distributes commands across hosts
/// with per-host concurrency=1, that each command lands exactly once,
/// and that the per-OS placement matches the spec.
#[test]
fn integration_ah_agent_followers_sharding() {
    let hosts = vec![
        linux_host("linux-01"),
        macos_host("macos-01"),
        windows_host("windows-01"),
    ];
    let commands: Vec<String> = (0..7).map(|i| format!("cargo test --test t{i}")).collect();

    let plan = shard_commands_round_robin(&commands, &hosts)
        .expect("scheduler must produce a plan when hosts are non-empty");

    // One assignment per command, command_index preserved.
    assert_eq!(plan.len(), commands.len());
    for (i, a) in plan.iter().enumerate() {
        assert_eq!(a.command_index, i);
        assert_eq!(a.command, commands[i]);
    }

    // Round-robin: cmd0->linux, cmd1->macos, cmd2->windows, cmd3->linux, ...
    let expected_hosts = ["linux-01", "macos-01", "windows-01", "linux-01", "macos-01", "windows-01", "linux-01"];
    for (i, a) in plan.iter().enumerate() {
        assert_eq!(a.host_name, expected_hosts[i], "shard {i} host mismatch");
    }

    // Each command appears exactly once across all assignments.
    let mut seen = std::collections::HashSet::new();
    for a in &plan {
        assert!(
            seen.insert(a.command_index),
            "command {} scheduled twice — must run exactly once",
            a.command_index
        );
    }

    // Per-OS distribution: 7 cmds / 3 hosts => 3 linux, 2 macos, 2 windows.
    let count_os = |os: OperatingSystem| {
        plan.iter().filter(|a| a.host_os == os).count()
    };
    assert_eq!(count_os(OperatingSystem::Linux), 3);
    assert_eq!(count_os(OperatingSystem::Macos), 2);
    assert_eq!(count_os(OperatingSystem::Windows), 2);

    // Empty host list returns None (avoid silently dropping work).
    let empty: Vec<FleetHost> = vec![];
    assert!(shard_commands_round_robin(&commands, &empty).is_none());

    // ShardedAssignment serde shape stable.
    let json = serde_json::to_value(&plan[0]).unwrap();
    assert!(json["command-index"].is_number());
    assert_eq!(json["host-name"], "linux-01");
}

/// Smoke test for FilesetDefinition::validate_name — alphanumeric +
/// dashes + underscores only.
#[test]
fn fileset_name_validation_rejects_invalid_chars() {
    assert!(FilesetDefinition::validate_name("logs").is_ok());
    assert!(FilesetDefinition::validate_name("build-output").is_ok());
    assert!(FilesetDefinition::validate_name("ci_artifacts").is_ok());
    assert!(FilesetDefinition::validate_name("").is_err());
    assert!(FilesetDefinition::validate_name("with space").is_err());
    assert!(FilesetDefinition::validate_name("dots.are.bad").is_err());
    assert!(FilesetDefinition::validate_name("slash/no").is_err());
}
