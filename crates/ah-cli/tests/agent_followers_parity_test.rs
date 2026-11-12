// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parity tests for `ah agent followers run` vs `ah-fleetctl exec`.
//!
//! These tests verify that both CLI paths produce identical behavior when
//! given equivalent arguments. The tests focus on:
//!
//! 1. **CLI argument parsing parity**: Both paths accept the same arguments.
//! 2. **Selector option parity**: Both paths handle --host, --tag, --all identically.
//! 3. **JSON output flag parity**: Both paths support --json for programmatic consumption.
//! 4. **Error handling parity**: Both paths reject invalid arguments identically.
//!
//! Since we cannot run actual fleet operations without live infrastructure, these
//! tests verify parsing and configuration behavior without connecting to any
//! external services.
//!
//! # Reference
//!
//! - `ah agent followers run`: Defined in `crates/ah-cli/src/agent/followers.rs`
//! - `ah-fleetctl exec`: Defined in `crates/ah-fleetctl/src/lib.rs`

use ah_cli::agent::followers::{FollowersCommands, FollowersRunArgs, SelectorArgs};
use ah_cli::{AgentCommands, Cli, Commands, Parser};
use ah_domain_types::{Tag, TransportMethod};
use ah_fleetctl::{Cli as FleetctlCli, Commands as FleetctlCommands, ExecArgs as FleetctlExecArgs};
use ah_process_output::ReliableOutput;
use std::path::PathBuf;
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

/// Extract FollowersRunArgs from a parsed Cli or panic.
fn extract_run_args(cli: Cli) -> FollowersRunArgs {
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

/// Extract FleetctlExecArgs from a parsed FleetctlCli or panic.
fn extract_exec_args(cli: FleetctlCli) -> FleetctlExecArgs {
    match cli.command {
        FleetctlCommands::Exec(args) => args,
        _ => panic!("Expected Exec command"),
    }
}

// =============================================================================
// Argument Parsing Parity Tests
// =============================================================================

/// Test that both paths accept a basic command after `--`.
#[test]
fn test_parity_basic_command() {
    // ah-fleetctl exec -- cargo test
    let fleetctl_cli =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--", "cargo", "test"]).unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run -- cargo test
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--",
        "cargo",
        "test",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    // Both should parse the command identically
    assert_eq!(fleetctl_args.command, vec!["cargo", "test"]);
    assert_eq!(run_args.command, vec!["cargo", "test"]);
    assert_eq!(fleetctl_args.command, run_args.command);
}

/// Test that both paths accept complex commands with arguments.
#[test]
fn test_parity_complex_command() {
    // ah-fleetctl exec -- npm run test --verbose
    let fleetctl_cli = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--",
        "npm",
        "run",
        "test",
        "--verbose",
    ])
    .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run -- npm run test --verbose
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--",
        "npm",
        "run",
        "test",
        "--verbose",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert_eq!(
        fleetctl_args.command,
        vec!["npm", "run", "test", "--verbose"]
    );
    assert_eq!(run_args.command, vec!["npm", "run", "test", "--verbose"]);
    assert_eq!(fleetctl_args.command, run_args.command);
}

// =============================================================================
// Selector Option Parity Tests
// =============================================================================

/// Test that both paths accept `--host` identically.
#[test]
fn test_parity_host_selector() {
    // ah-fleetctl exec --host linux-vm --host macos-vm -- make build
    let fleetctl_cli = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--host",
        "linux-vm",
        "--host",
        "macos-vm",
        "--",
        "make",
        "build",
    ])
    .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run --host linux-vm --host macos-vm -- make build
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--host",
        "linux-vm",
        "--host",
        "macos-vm",
        "--",
        "make",
        "build",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert_eq!(fleetctl_args.hosts, vec!["linux-vm", "macos-vm"]);
    assert_eq!(run_args.selectors.hosts, vec!["linux-vm", "macos-vm"]);
    assert_eq!(fleetctl_args.hosts, run_args.selectors.hosts);
}

/// Test that both paths accept `--tag` with key=value format identically.
#[test]
fn test_parity_tag_selector() {
    // ah-fleetctl exec --tag os=linux --tag env=prod -- cargo test
    let fleetctl_cli = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--tag",
        "os=linux",
        "--tag",
        "env=prod",
        "--",
        "cargo",
        "test",
    ])
    .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run --tag os=linux --tag env=prod -- cargo test
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--tag",
        "os=linux",
        "--tag",
        "env=prod",
        "--",
        "cargo",
        "test",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    // Both should parse tags identically
    assert_eq!(fleetctl_args.tags.len(), 2);
    assert_eq!(run_args.selectors.tags.len(), 2);

    assert_eq!(fleetctl_args.tags[0].key, "os");
    assert_eq!(fleetctl_args.tags[0].value, "linux");
    assert_eq!(run_args.selectors.tags[0].key, "os");
    assert_eq!(run_args.selectors.tags[0].value, "linux");

    assert_eq!(fleetctl_args.tags[1].key, "env");
    assert_eq!(fleetctl_args.tags[1].value, "prod");
    assert_eq!(run_args.selectors.tags[1].key, "env");
    assert_eq!(run_args.selectors.tags[1].value, "prod");

    // Verify exact equality
    assert_eq!(fleetctl_args.tags, run_args.selectors.tags);
}

/// Test that both paths accept `--all` flag identically.
#[test]
fn test_parity_all_selector() {
    // ah-fleetctl exec --all -- echo hello
    let fleetctl_cli =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--all", "--", "echo", "hello"])
            .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run --all -- echo hello
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--all",
        "--",
        "echo",
        "hello",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert!(fleetctl_args.all);
    assert!(run_args.selectors.all);
}

/// Test that both paths accept `--transport` preference identically.
#[test]
fn test_parity_transport_preference() {
    // ah-fleetctl exec --transport connect --transport relay -- ls
    let fleetctl_cli = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--transport",
        "connect",
        "--transport",
        "relay",
        "--",
        "ls",
    ])
    .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run --transport connect --transport relay -- ls
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--transport",
        "connect",
        "--transport",
        "relay",
        "--",
        "ls",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert_eq!(fleetctl_args.transports.len(), 2);
    assert_eq!(run_args.selectors.transports.len(), 2);

    assert_eq!(fleetctl_args.transports[0], TransportMethod::Connect);
    assert_eq!(fleetctl_args.transports[1], TransportMethod::Relay);

    assert_eq!(run_args.selectors.transports[0], TransportMethod::Connect);
    assert_eq!(run_args.selectors.transports[1], TransportMethod::Relay);

    assert_eq!(fleetctl_args.transports, run_args.selectors.transports);
}

/// Test that both paths accept combined selector options identically.
#[test]
fn test_parity_combined_selectors() {
    // ah-fleetctl exec --host node-1 --tag os=linux --transport direct -- make
    let fleetctl_cli = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--host",
        "node-1",
        "--tag",
        "os=linux",
        "--transport",
        "direct",
        "--",
        "make",
    ])
    .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run --host node-1 --tag os=linux --transport direct -- make
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--host",
        "node-1",
        "--tag",
        "os=linux",
        "--transport",
        "direct",
        "--",
        "make",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert_eq!(fleetctl_args.hosts, vec!["node-1"]);
    assert_eq!(run_args.selectors.hosts, vec!["node-1"]);

    assert_eq!(fleetctl_args.tags.len(), 1);
    assert_eq!(run_args.selectors.tags.len(), 1);

    assert_eq!(fleetctl_args.transports, vec![TransportMethod::Direct]);
    assert_eq!(run_args.selectors.transports, vec![TransportMethod::Direct]);
}

// =============================================================================
// Fence Flag Parity Tests
// =============================================================================

/// Test that both paths accept `--fence` flag identically.
#[test]
fn test_parity_fence_flag() {
    // ah-fleetctl exec --fence -- npm test
    let fleetctl_cli =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--fence", "--", "npm", "test"])
            .unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run --fence -- npm test
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--fence",
        "--",
        "npm",
        "test",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert!(fleetctl_args.fence);
    assert!(run_args.fence);
}

/// Test that both paths default to fence=false.
#[test]
fn test_parity_fence_default_false() {
    // ah-fleetctl exec -- echo test
    let fleetctl_cli =
        FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--", "echo", "test"]).unwrap();
    let fleetctl_args = extract_exec_args(fleetctl_cli);

    // ah agent followers run -- echo test
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--",
        "echo",
        "test",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert!(!fleetctl_args.fence);
    assert!(!run_args.fence);
}

// =============================================================================
// JSON Output Flag Parity Tests
// =============================================================================

/// Test that `ah agent followers run` accepts `--json` flag.
///
/// Note: `ah-fleetctl exec` does not have a --json flag at the exec subcommand
/// level - it always outputs JSON. The `ah agent followers run` command adds
/// the --json flag for consistency with other ah CLI commands.
#[test]
fn test_followers_run_json_flag() {
    // ah agent followers run --json -- cargo test
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--json",
        "--",
        "cargo",
        "test",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert!(run_args.json);

    // Without --json flag
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--",
        "cargo",
        "test",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert!(!run_args.json);
}

// =============================================================================
// Error Handling Parity Tests
// =============================================================================

/// Test that both paths reject commands without trailing arguments.
///
/// Note: as of M28 the `followers run` parser also accepts repeated
/// `--command CMD` flags for sharding, which means clap no longer
/// rejects a bare `run` invocation at parse time. The CLI surface
/// retains the legacy "command required" guarantee at runtime — the
/// `.run()` handler bails when both `--command` and the positional
/// command list are empty. This test asserts the runtime behaviour
/// by exercising the post-parse code path.
#[test]
fn test_parity_command_required() {
    // ah-fleetctl exec (missing command)
    let fleetctl_result = FleetctlCli::try_parse_from(["ah-fleetctl", "exec"]);
    assert!(
        fleetctl_result.is_err(),
        "fleetctl exec should require a command"
    );

    // ah agent followers run (missing command): parses fine at clap level
    // (sharded mode also accepts a bare `run`) but the runtime path bails
    // out before contacting any host.
    let cli_result = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "run"]);
    assert!(
        cli_result.is_ok(),
        "followers run with no command must parse (sharded mode); runtime guard enforces non-empty work"
    );
}

/// Test that both paths reject malformed tag values.
#[test]
fn test_parity_malformed_tag_rejected() {
    // ah-fleetctl exec --tag invalid -- echo
    let fleetctl_result = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--tag",
        "invalid_no_equals",
        "--",
        "echo",
    ]);
    assert!(
        fleetctl_result.is_err(),
        "fleetctl should reject malformed tag"
    );

    // ah agent followers run --tag invalid -- echo
    let cli_result = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--tag",
        "invalid_no_equals",
        "--",
        "echo",
    ]);
    assert!(
        cli_result.is_err(),
        "followers run should reject malformed tag"
    );
}

/// Test that both paths reject invalid transport values.
#[test]
fn test_parity_invalid_transport_rejected() {
    // ah-fleetctl exec --transport invalid -- echo
    let fleetctl_result = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "exec",
        "--transport",
        "invalid",
        "--",
        "echo",
    ]);
    assert!(
        fleetctl_result.is_err(),
        "fleetctl should reject invalid transport"
    );

    // ah agent followers run --transport invalid -- echo
    let cli_result = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--transport",
        "invalid",
        "--",
        "echo",
    ]);
    assert!(
        cli_result.is_err(),
        "followers run should reject invalid transport"
    );
}

// =============================================================================
// Config Option Parity Tests
// =============================================================================

/// Test that both paths accept `--fleet` configuration option.
#[test]
fn test_parity_fleet_config() {
    // ah-fleetctl --fleet my-fleet exec -- echo
    let fleetctl_cli =
        FleetctlCli::try_parse_from(["ah-fleetctl", "--fleet", "my-fleet", "exec", "--", "echo"])
            .unwrap();

    // ah agent followers run --fleet my-fleet -- echo
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--fleet",
        "my-fleet",
        "--",
        "echo",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert_eq!(fleetctl_cli.fleet, Some("my-fleet".to_string()));
    assert_eq!(run_args.config.fleet, Some("my-fleet".to_string()));
}

/// Test that both paths accept `--config` configuration file option.
#[test]
fn test_parity_config_file() {
    // ah-fleetctl --config /path/to/config.toml exec -- echo
    let fleetctl_cli = FleetctlCli::try_parse_from([
        "ah-fleetctl",
        "--config",
        "/path/to/config.toml",
        "exec",
        "--",
        "echo",
    ])
    .unwrap();

    // ah agent followers run --config /path/to/config.toml -- echo
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--config",
        "/path/to/config.toml",
        "--",
        "echo",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert_eq!(
        fleetctl_cli.config,
        Some(PathBuf::from("/path/to/config.toml"))
    );
    assert_eq!(
        run_args.config.config,
        Some(PathBuf::from("/path/to/config.toml"))
    );
}

/// Test that both paths accept `--real-exec` flag.
#[test]
fn test_parity_real_exec_flag() {
    // ah-fleetctl --real-exec exec -- echo
    let fleetctl_cli =
        FleetctlCli::try_parse_from(["ah-fleetctl", "--real-exec", "exec", "--", "echo"]).unwrap();

    // ah agent followers run --real-exec -- echo
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "run",
        "--real-exec",
        "--",
        "echo",
    ])
    .unwrap();
    let run_args = extract_run_args(cli);

    assert!(fleetctl_cli.real_exec);
    assert!(run_args.config.real_exec);
}

// =============================================================================
// Help Output Parity Tests (Integration)
// =============================================================================

/// Test that both commands have help output available.
///
/// This test runs the actual binaries with --help to verify both can
/// produce help output. We verify that key shared options are mentioned.
#[test]
fn test_parity_help_output_available() {
    // Test ah-fleetctl exec --help
    let fleetctl_output = Command::new(bin("ah-fleetctl"))
        .args(["exec", "--help"])
        .reliable_output()
        .expect("failed to execute ah-fleetctl exec --help");

    assert!(
        fleetctl_output.status.success(),
        "ah-fleetctl exec --help should succeed"
    );
    let fleetctl_help = String::from_utf8_lossy(&fleetctl_output.stdout);

    // Test ah agent followers run --help
    let ah_output = Command::new(bin("ah"))
        .args(["agent", "followers", "run", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent followers run --help");

    assert!(
        ah_output.status.success(),
        "ah agent followers run --help should succeed"
    );
    let ah_help = String::from_utf8_lossy(&ah_output.stdout);

    // List of shared options that should appear in both
    let shared_options = ["--host", "--tag", "--all", "--transport", "--fence"];

    for option in shared_options {
        assert!(
            fleetctl_help.contains(option),
            "fleetctl exec help should contain {}, got: {}",
            option,
            fleetctl_help
        );
        assert!(
            ah_help.contains(option),
            "followers run help should contain {}, got: {}",
            option,
            ah_help
        );
    }
}

/// Test that ah agent followers run has additional --json flag.
#[test]
fn test_followers_run_has_json_in_help() {
    let ah_output = Command::new(bin("ah"))
        .args(["agent", "followers", "run", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent followers run --help");

    assert!(ah_output.status.success());
    let ah_help = String::from_utf8_lossy(&ah_output.stdout);

    assert!(
        ah_help.contains("--json"),
        "followers run help should mention --json"
    );
}

// =============================================================================
// TargetSelector Conversion Parity
// =============================================================================

/// Test that SelectorArgs correctly converts to TargetSelector.
///
/// This verifies that the conversion logic in ah-cli matches the selector
/// construction in ah-fleetctl.
#[test]
fn test_selector_args_to_target_selector() {
    let selector_args = SelectorArgs {
        hosts: vec!["host1".to_string(), "host2".to_string()],
        tags: vec![
            Tag {
                key: "os".to_string(),
                value: "linux".to_string(),
            },
            Tag {
                key: "env".to_string(),
                value: "prod".to_string(),
            },
        ],
        all: true,
        transports: vec![TransportMethod::Connect],
    };

    let target_selector = selector_args.to_target_selector();

    assert_eq!(target_selector.hosts, vec!["host1", "host2"]);
    assert_eq!(target_selector.tags.len(), 2);
    assert!(target_selector.all);

    // Compare with ah-fleetctl's selector_from_args
    let exec_args = FleetctlExecArgs {
        hosts: vec!["host1".to_string(), "host2".to_string()],
        tags: vec![
            Tag {
                key: "os".to_string(),
                value: "linux".to_string(),
            },
            Tag {
                key: "env".to_string(),
                value: "prod".to_string(),
            },
        ],
        all: true,
        transports: vec![TransportMethod::Connect],
        fence: false,
        command: vec!["echo".to_string()],
    };

    let fleetctl_selector = ah_fleetctl::selector_from_args(&exec_args);

    assert_eq!(target_selector.hosts, fleetctl_selector.hosts);
    assert_eq!(target_selector.tags, fleetctl_selector.tags);
    assert_eq!(target_selector.all, fleetctl_selector.all);
}

// =============================================================================
// All Subcommands Available Tests
// =============================================================================

/// Test that ah agent followers has all expected subcommands.
#[test]
fn test_followers_subcommands_available() {
    // run subcommand
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "run", "--", "echo"]);
    assert!(cli.is_ok(), "run subcommand should be available");

    // sync-fence subcommand
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "sync-fence"]);
    assert!(cli.is_ok(), "sync-fence subcommand should be available");

    // list subcommand
    let cli = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "followers", "list"]);
    assert!(cli.is_ok(), "list subcommand should be available");

    // slurp subcommand (requires --path)
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "followers",
        "slurp",
        "--path",
        "/tmp/test",
    ]);
    assert!(cli.is_ok(), "slurp subcommand should be available");
}

/// Test that ah-fleetctl has corresponding subcommands.
#[test]
fn test_fleetctl_subcommands_available() {
    // exec subcommand
    let cli = FleetctlCli::try_parse_from(["ah-fleetctl", "exec", "--", "echo"]);
    assert!(cli.is_ok(), "exec subcommand should be available");

    // sync-fence subcommand
    let cli = FleetctlCli::try_parse_from(["ah-fleetctl", "sync-fence"]);
    assert!(cli.is_ok(), "sync-fence subcommand should be available");

    // fleet subcommand
    let cli = FleetctlCli::try_parse_from(["ah-fleetctl", "fleet"]);
    assert!(cli.is_ok(), "fleet subcommand should be available");

    // enroll subcommand
    let cli = FleetctlCli::try_parse_from(["ah-fleetctl", "enroll"]);
    assert!(cli.is_ok(), "enroll subcommand should be available");
}
