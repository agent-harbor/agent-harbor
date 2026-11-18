// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parity tests for standalone binaries vs `ah` subcommands.
//!
//! These tests verify that standalone binaries match their corresponding
//! `ah` subcommands in terms of:
//!
//! 1. **CLI flags accepted**: Both accept the same arguments.
//! 2. **Help output options**: Both show the same available options.
//! 3. **Error messages**: Both reject invalid arguments consistently.
//!
//! # Covered Binaries
//!
//! 1. **ah-access-pointd vs ah agent access-point**: Access point daemon
//! 2. **ah-followerd vs ah agent enroll**: Follower enrollment (covered by agent_enroll_parity_test.rs)
//! 3. **ah-fleetctl vs ah agent followers**: Fleet control operations
//!
//! Since these are CLI parity tests, they focus on argument parsing and help
//! output without requiring live infrastructure.
//!
//! # Reference
//!
//! - M11.5: "make standalone binaries thin wrappers"
//! - `ah agent access-point`: Defined in `crates/ah-cli/src/agent/access_point.rs`
//! - `ah-access-pointd`: Defined in `crates/ah-access-pointd/src/lib.rs`
//! - `ah-fleetctl`: Defined in `crates/ah-fleetctl/src/lib.rs`

use ah_access_pointd::Args as AccessPointdArgs;
use ah_cli::agent::access_point::AccessPointArgs;
use ah_cli::agent::followers::{
    FollowersCommands, FollowersListArgs, FollowersRunArgs, FollowersSyncFenceArgs,
};
use ah_cli::{AgentCommands, Cli, Commands, Parser};
use ah_fleetctl::{
    Cli as FleetctlCli, Commands as FleetctlCommands, DEFAULT_SYNC_FENCE_TIMEOUT_SECS,
};
use ah_process_output::ReliableOutput;
use std::process::Command;

#[path = "common/workspace_bin.rs"]
mod workspace_bin;

/// The binary `name`: `ah` is this package's own (Cargo sets
/// `CARGO_BIN_EXE_ah`); the standalone daemons and `ah-fleetctl` belong to
/// sibling packages of the same name and are located, or built, by
/// [`workspace_bin::workspace_bin`].
fn bin(name: &str) -> std::path::PathBuf {
    match name {
        "ah" => std::path::PathBuf::from(env!("CARGO_BIN_EXE_ah")),
        other => workspace_bin::workspace_bin(other, other),
    }
}

// =============================================================================
// Helper Functions
// =============================================================================

/// Extract AccessPointArgs from a parsed Cli or panic.
fn extract_access_point_args(cli: Cli) -> AccessPointArgs {
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::AccessPoint(args) => args.access_point.clone(),
            _ => panic!("Expected AccessPoint subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Extract FollowersRunArgs from a parsed Cli or panic.
fn extract_followers_run_args(cli: Cli) -> FollowersRunArgs {
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::Run(args) => args.clone(),
                _ => panic!("Expected Run subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Extract FollowersSyncFenceArgs from a parsed Cli or panic.
fn extract_followers_sync_fence_args(cli: Cli) -> FollowersSyncFenceArgs {
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::SyncFence(args) => args.clone(),
                _ => panic!("Expected SyncFence subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Extract FollowersListArgs from a parsed Cli or panic.
fn extract_followers_list_args(cli: Cli) -> FollowersListArgs {
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::List(args) => args.clone(),
                _ => panic!("Expected List subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

// =============================================================================
// ah-access-pointd vs ah agent access-point
// =============================================================================

/// Test that ah-access-pointd has help output.
#[test]
fn test_access_pointd_help_available() {
    let output = Command::new(bin("ah-access-pointd"))
        .arg("--help")
        .reliable_output()
        .expect("failed to execute ah-access-pointd --help");

    assert!(
        output.status.success(),
        "ah-access-pointd --help should succeed"
    );

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("--config") || help.contains("config"),
        "access-pointd help should mention --config"
    );
    assert!(
        help.contains("--fleet") || help.contains("fleet"),
        "access-pointd help should mention --fleet"
    );
}

/// Test that ah agent access-point has help output.
#[test]
fn test_ah_agent_access_point_help_available() {
    let output = Command::new(bin("ah"))
        .args(["agent", "access-point", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent access-point --help");

    assert!(
        output.status.success(),
        "ah agent access-point --help should succeed"
    );

    let help = String::from_utf8_lossy(&output.stdout);
    // ah agent access-point focuses on ACP functionality
    assert!(
        help.contains("--acp-uds") || help.contains("acp"),
        "access-point help should mention ACP-related options"
    );
}

/// Test that both access point binaries share common fleet-related flags.
///
/// Note: ah-access-pointd and ah agent access-point have different focuses:
/// - ah-access-pointd: Primarily for fleet inventory resolution
/// - ah agent access-point: Primarily for ACP (Agent Client Protocol) with optional fleet
///
/// However, both should support fleet configuration when fleet services are enabled.
#[test]
fn test_access_point_shared_fleet_flags() {
    // ah-access-pointd accepts --fleet
    let accesspointd_result =
        AccessPointdArgs::try_parse_from(["ah-access-pointd", "--fleet", "test-fleet"]);
    assert!(
        accesspointd_result.is_ok(),
        "ah-access-pointd should accept --fleet"
    );
    let accesspointd_args = accesspointd_result.unwrap();
    assert_eq!(accesspointd_args.fleet, Some("test-fleet".to_string()));

    // ah agent access-point accepts --fleet-name for fleet services
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "access-point",
        "--fleet-name",
        "test-fleet",
    ]);
    assert!(
        cli.is_ok(),
        "ah agent access-point should accept --fleet-name"
    );
    let access_point_args = extract_access_point_args(cli.unwrap());
    assert_eq!(access_point_args.fleet_name, Some("test-fleet".to_string()));
}

/// Test that ah-access-pointd accepts config file path.
#[test]
fn test_access_pointd_config_arg() {
    let args =
        AccessPointdArgs::try_parse_from(["ah-access-pointd", "--config", "/path/to/config.toml"])
            .unwrap();

    assert_eq!(
        args.config,
        Some(std::path::PathBuf::from("/path/to/config.toml"))
    );
}

/// Test that ah agent access-point accepts fleet config path.
#[test]
fn test_ah_access_point_fleet_config_arg() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "access-point",
        "--fleet-config",
        "/path/to/fleet.yaml",
    ])
    .unwrap();

    let args = extract_access_point_args(cli);
    assert_eq!(
        args.fleet_config,
        Some(std::path::PathBuf::from("/path/to/fleet.yaml"))
    );
}

// =============================================================================
// ah-fleetctl vs ah agent followers
// =============================================================================

/// Test that ah-fleetctl has help output.
#[test]
fn test_fleetctl_help_available() {
    let output = Command::new(bin("ah-fleetctl"))
        .arg("--help")
        .reliable_output()
        .expect("failed to execute ah-fleetctl --help");

    assert!(output.status.success(), "ah-fleetctl --help should succeed");

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("exec") || help.contains("Exec"),
        "fleetctl help should mention exec subcommand"
    );
    assert!(
        help.contains("sync-fence") || help.contains("SyncFence"),
        "fleetctl help should mention sync-fence subcommand"
    );
}

/// Test that ah agent followers has help output.
#[test]
fn test_ah_agent_followers_help_available() {
    let output = Command::new(bin("ah"))
        .args(["agent", "followers", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent followers --help");

    assert!(
        output.status.success(),
        "ah agent followers --help should succeed"
    );

    let help = String::from_utf8_lossy(&output.stdout);
    assert!(
        help.contains("run") || help.contains("Run"),
        "followers help should mention run subcommand"
    );
    assert!(
        help.contains("sync-fence") || help.contains("SyncFence"),
        "followers help should mention sync-fence subcommand"
    );
    assert!(
        help.contains("list") || help.contains("List"),
        "followers help should mention list subcommand"
    );
}

// =============================================================================
// ah-fleetctl exec vs ah agent followers run (Subcommand parity)
// =============================================================================

/// Test that both exec/run subcommands accept the same host selectors.
#[test]
fn test_fleetctl_exec_vs_followers_run_host_selector() {
    // ah-fleetctl exec --host node-1 -- echo
    let fleetctl =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--host", "node-1", "--", "echo"])
            .unwrap();

    // ah agent followers run --host node-1 -- echo
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--host",
        "node-1",
        "--",
        "echo",
    ])
    .unwrap();

    match fleetctl.command {
        FleetctlCommands::Exec(args) => {
            assert_eq!(args.hosts, vec!["node-1"]);
        }
        _ => panic!("Expected Exec command"),
    }

    let run_args = extract_followers_run_args(cli);
    assert_eq!(run_args.selectors.hosts, vec!["node-1"]);
}

/// Test that both subcommands accept tag selectors identically.
#[test]
fn test_fleetctl_exec_vs_followers_run_tag_selector() {
    // ah-fleetctl exec --tag os=linux -- echo
    let fleetctl =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--tag", "os=linux", "--", "echo"])
            .unwrap();

    // ah agent followers run --tag os=linux -- echo
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--tag",
        "os=linux",
        "--",
        "echo",
    ])
    .unwrap();

    match fleetctl.command {
        FleetctlCommands::Exec(args) => {
            assert_eq!(args.tags.len(), 1);
            assert_eq!(args.tags[0].key, "os");
            assert_eq!(args.tags[0].value, "linux");
        }
        _ => panic!("Expected Exec command"),
    }

    let run_args = extract_followers_run_args(cli);
    assert_eq!(run_args.selectors.tags.len(), 1);
    assert_eq!(run_args.selectors.tags[0].key, "os");
    assert_eq!(run_args.selectors.tags[0].value, "linux");
}

/// Test that both subcommands accept --all flag.
#[test]
fn test_fleetctl_exec_vs_followers_run_all_flag() {
    // ah-fleetctl exec --all -- echo
    let fleetctl =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--all", "--", "echo"]).unwrap();

    // ah agent followers run --all -- echo
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--all",
        "--",
        "echo",
    ])
    .unwrap();

    match fleetctl.command {
        FleetctlCommands::Exec(args) => {
            assert!(args.all);
        }
        _ => panic!("Expected Exec command"),
    }

    let run_args = extract_followers_run_args(cli);
    assert!(run_args.selectors.all);
}

// =============================================================================
// ah-fleetctl sync-fence vs ah agent followers sync-fence
// =============================================================================

/// Test that both sync-fence subcommands have the same default timeout.
#[test]
fn test_sync_fence_default_timeout_parity() {
    // ah-fleetctl sync-fence (default timeout)
    let fleetctl = FleetctlCli::try_parse_from(["ah-fleetctl", "sync-fence"]).unwrap();

    // ah agent followers sync-fence (default timeout)
    let cli =
        ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "sync-fence"]).unwrap();

    match fleetctl.command {
        FleetctlCommands::SyncFence(args) => {
            assert_eq!(args.timeout, DEFAULT_SYNC_FENCE_TIMEOUT_SECS);
        }
        _ => panic!("Expected SyncFence command"),
    }

    let sync_fence_args = extract_followers_sync_fence_args(cli);
    assert_eq!(sync_fence_args.timeout, DEFAULT_SYNC_FENCE_TIMEOUT_SECS);
}

/// Test that both sync-fence subcommands accept custom timeout.
#[test]
fn test_sync_fence_custom_timeout_parity() {
    // ah-fleetctl sync-fence --timeout 60
    let fleetctl =
        FleetctlCli::try_parse_from(["ah-fleetctl", "sync-fence", "--timeout", "60"]).unwrap();

    // ah agent followers sync-fence --timeout 60
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "sync-fence",
        "--timeout",
        "60",
    ])
    .unwrap();

    match fleetctl.command {
        FleetctlCommands::SyncFence(args) => {
            assert_eq!(args.timeout, 60);
        }
        _ => panic!("Expected SyncFence command"),
    }

    let sync_fence_args = extract_followers_sync_fence_args(cli);
    assert_eq!(sync_fence_args.timeout, 60);
}

/// Test that both sync-fence subcommands accept project directory.
#[test]
fn test_sync_fence_project_dir_parity() {
    // ah-fleetctl sync-fence --project-dir /path/to/project
    let fleetctl = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "sync-fence",
        "--project-dir",
        "/path/to/project",
    ])
    .unwrap();

    // ah agent followers sync-fence --project-dir /path/to/project
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "sync-fence",
        "--project-dir",
        "/path/to/project",
    ])
    .unwrap();

    match fleetctl.command {
        FleetctlCommands::SyncFence(args) => {
            assert_eq!(
                args.project_dir,
                Some(std::path::PathBuf::from("/path/to/project"))
            );
        }
        _ => panic!("Expected SyncFence command"),
    }

    let sync_fence_args = extract_followers_sync_fence_args(cli);
    assert_eq!(
        sync_fence_args.project_dir,
        Some(std::path::PathBuf::from("/path/to/project"))
    );
}

// =============================================================================
// ah-fleetctl fleet vs ah agent followers list
// =============================================================================

/// Test that ah-fleetctl fleet and ah agent followers list both exist.
#[test]
fn test_fleet_list_subcommands_exist() {
    // ah-fleetctl fleet
    let fleetctl = FleetctlCli::try_parse_from(["ah-fleetctl", "fleet"]);
    assert!(fleetctl.is_ok(), "ah-fleetctl fleet should parse");

    // ah agent followers list
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "list"]);
    assert!(cli.is_ok(), "ah agent followers list should parse");
}

/// Test that both list commands have JSON output.
#[test]
fn test_fleet_list_json_parity() {
    // ah-fleetctl fleet --json (default is true)
    let fleetctl = FleetctlCli::try_parse_from(["ah-fleetctl", "fleet"]).unwrap();
    match fleetctl.command {
        FleetctlCommands::Fleet(args) => {
            assert!(args.json, "fleetctl fleet should default to JSON output");
        }
        _ => panic!("Expected Fleet command"),
    }

    // ah agent followers list --json
    let cli =
        ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "list", "--json"]).unwrap();
    let list_args = extract_followers_list_args(cli);
    assert!(list_args.json, "followers list should accept --json flag");
}

// =============================================================================
// Error Handling Parity
// =============================================================================

/// Test that both CLIs reject unknown subcommands consistently.
#[test]
fn test_unknown_subcommand_rejected() {
    // ah-fleetctl unknown-subcommand
    let fleetctl_result = FleetctlCli::try_parse_from(["ah-fleetctl", "unknown-subcommand"]);
    assert!(
        fleetctl_result.is_err(),
        "ah-fleetctl should reject unknown subcommand"
    );

    // ah agent followers unknown-subcommand
    let cli_result =
        ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "unknown-subcommand"]);
    assert!(
        cli_result.is_err(),
        "ah agent followers should reject unknown subcommand"
    );
}

/// Test that both CLIs reject invalid flag values.
#[test]
fn test_invalid_flag_values_rejected() {
    // ah-fleetctl sync-fence --timeout not-a-number
    let fleetctl_result =
        FleetctlCli::try_parse_from(["ah-fleetctl", "sync-fence", "--timeout", "not-a-number"]);
    assert!(
        fleetctl_result.is_err(),
        "ah-fleetctl should reject non-numeric timeout"
    );

    // ah agent followers sync-fence --timeout not-a-number
    let cli_result = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "sync-fence",
        "--timeout",
        "not-a-number",
    ]);
    assert!(
        cli_result.is_err(),
        "ah agent followers should reject non-numeric timeout"
    );
}

// =============================================================================
// Integration: Help Output Consistency
// =============================================================================

/// Test that ah-fleetctl exec and ah agent followers run help outputs mention
/// the same core options.
#[test]
fn test_exec_run_help_shared_options() {
    let fleetctl_output = Command::new(bin("ah-fleetctl"))
        .args(["exec", "--help"])
        .reliable_output()
        .expect("failed to execute ah-fleetctl exec --help");

    let ah_output = Command::new(bin("ah"))
        .args(["agent", "followers", "run", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent followers run --help");

    assert!(fleetctl_output.status.success());
    assert!(ah_output.status.success());

    let fleetctl_help = String::from_utf8_lossy(&fleetctl_output.stdout);
    let ah_help = String::from_utf8_lossy(&ah_output.stdout);

    // Both should mention these core selector options
    let core_options = ["--host", "--tag", "--all", "--transport", "--fence"];

    for option in core_options {
        assert!(
            fleetctl_help.contains(option),
            "ah-fleetctl exec help should contain {}",
            option
        );
        assert!(
            ah_help.contains(option),
            "ah agent followers run help should contain {}",
            option
        );
    }
}

/// Test that ah-fleetctl sync-fence and ah agent followers sync-fence help
/// outputs mention the same options.
#[test]
fn test_sync_fence_help_shared_options() {
    let fleetctl_output = Command::new(bin("ah-fleetctl"))
        .args(["sync-fence", "--help"])
        .reliable_output()
        .expect("failed to execute ah-fleetctl sync-fence --help");

    let ah_output = Command::new(bin("ah"))
        .args(["agent", "followers", "sync-fence", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent followers sync-fence --help");

    assert!(fleetctl_output.status.success());
    assert!(ah_output.status.success());

    let fleetctl_help = String::from_utf8_lossy(&fleetctl_output.stdout);
    let ah_help = String::from_utf8_lossy(&ah_output.stdout);

    // Both should mention these options
    let shared_options = ["--timeout", "--project-dir"];

    for option in shared_options {
        assert!(
            fleetctl_help.contains(option),
            "ah-fleetctl sync-fence help should contain {}",
            option
        );
        assert!(
            ah_help.contains(option),
            "ah agent followers sync-fence help should contain {}",
            option
        );
    }
}

// =============================================================================
// Subcommand Mapping Table
// =============================================================================

/// Document the mapping between standalone binaries and ah subcommands.
///
/// This test serves as documentation of the expected parity between:
/// | Standalone Binary   | ah Subcommand            | Coverage          |
/// |---------------------|--------------------------|-------------------|
/// | ah-followerd        | ah agent enroll          | agent_enroll_parity_test.rs |
/// | ah-access-pointd    | ah agent access-point    | this file         |
/// | ah-fleetctl exec    | ah agent followers run   | this file         |
/// | ah-fleetctl sync-fence | ah agent followers sync-fence | this file |
/// | ah-fleetctl fleet   | ah agent followers list  | this file         |
/// | ah-fleetctl enroll  | ah agent enroll          | agent_enroll_parity_test.rs |
#[test]
fn test_subcommand_mapping_documented() {
    // Verify each mapping exists by trying to parse minimal valid commands

    // ah-followerd vs ah agent enroll (covered elsewhere, just verify existence)
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://example.com",
    ]);
    assert!(cli.is_ok(), "ah agent enroll should be available");

    // ah-access-pointd vs ah agent access-point
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "access-point"]);
    assert!(cli.is_ok(), "ah agent access-point should be available");

    // ah-fleetctl exec vs ah agent followers run
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "run", "--", "echo"]);
    assert!(cli.is_ok(), "ah agent followers run should be available");

    // ah-fleetctl sync-fence vs ah agent followers sync-fence
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "sync-fence"]);
    assert!(
        cli.is_ok(),
        "ah agent followers sync-fence should be available"
    );

    // ah-fleetctl fleet vs ah agent followers list
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "list"]);
    assert!(cli.is_ok(), "ah agent followers list should be available");
}
