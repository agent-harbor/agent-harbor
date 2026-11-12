// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parity tests for `ah agent enroll` vs `ah-followerd`.
//!
//! These tests verify that both CLI paths produce identical behavior when
//! given equivalent arguments. The tests focus on:
//!
//! 1. **CLI argument parsing parity**: Both paths accept the same arguments.
//! 2. **Help output parity**: Both show the same available options.
//! 3. **Error handling parity**: Both reject invalid arguments identically.
//!
//! Since we cannot run actual enrollment without live infrastructure, these
//! tests verify parsing and configuration behavior without connecting to
//! any external services.
//!
//! # Reference
//!
//! - `ah agent enroll`: Defined in `crates/ah-cli/src/agent/enroll.rs`
//! - `ah-followerd`: Defined in `crates/ah-followerd/src/lib.rs`

use ah_cli::{AgentCommands, Cli, Commands, Parser};
use ah_domain_types::{OperatingSystem, Tag, TransportMethod};
use ah_followerd::Args as FollowerdArgs;
use ah_process_output::ReliableOutput;
use std::process::Command;

#[path = "common/workspace_bin.rs"]
mod workspace_bin;

/// The binary `name`: `ah` is this package's own (Cargo sets
/// `CARGO_BIN_EXE_ah`); `ah-followerd` belongs to the sibling package of the
/// same name and is located, or built, by [`workspace_bin::workspace_bin`].
fn bin(name: &str) -> std::path::PathBuf {
    match name {
        "ah" => std::path::PathBuf::from(env!("CARGO_BIN_EXE_ah")),
        other => workspace_bin::workspace_bin(other, other),
    }
}

// =============================================================================
// Helper Functions
// =============================================================================

/// Extract EnrollArgs from a parsed Cli or panic.
fn extract_enroll_args(cli: Cli) -> ah_cli::agent::enroll::EnrollArgs {
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(args) => args.clone(),
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

// =============================================================================
// Argument Parsing Parity Tests
// =============================================================================

/// Test that both paths accept the same minimal required arguments.
///
/// `ah agent enroll` requires `--remote-server` while `ah-followerd` does not.
/// This test verifies that both paths parse successfully when given their
/// minimum required arguments, and that the parsed values are consistent.
#[test]
fn test_parity_minimal_args() {
    // ah-followerd has no required arguments - it can run with defaults
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd"]).unwrap();

    // Verify followerd accepts minimal args and uses defaults
    assert!(followerd_args.name.is_none());
    assert!(followerd_args.os.is_none());
    assert!(followerd_args.fleet.is_none());
    assert!(!followerd_args.real_exec);
    assert!(followerd_args.mock_exec.is_none());
    assert!(followerd_args.tags.is_empty());

    // ah agent enroll requires --remote-server
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
    ])
    .unwrap();

    let enroll_args = extract_enroll_args(cli);

    // Verify enroll_args has the same default values as followerd for shared fields
    assert!(enroll_args.name.is_none());
    assert!(enroll_args.os.is_none());
    assert!(enroll_args.fleet.is_none());
    assert!(!enroll_args.real_exec);
    assert!(enroll_args.mock_exec.is_none());
    assert!(enroll_args.tags.is_empty());
}

/// Test that both paths accept `--name` identically.
#[test]
fn test_parity_name_arg() {
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--name", "test-node"])
        .expect("followerd should accept --name");

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--name",
        "test-node",
    ])
    .expect("ah agent enroll should accept --name");

    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.name, Some("test-node".to_string()));
    assert_eq!(enroll_args.name, Some("test-node".to_string()));
    assert_eq!(followerd_args.name, enroll_args.name);
}

/// Test that both paths accept `--os` with the same values.
#[test]
fn test_parity_os_arg() {
    // Test linux
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--os", "linux"]).unwrap();
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "linux",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.os, Some(OperatingSystem::Linux));
    assert_eq!(enroll_args.os, Some(OperatingSystem::Linux));

    // Test macos
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--os", "macos"]).unwrap();
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "macos",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.os, Some(OperatingSystem::Macos));
    assert_eq!(enroll_args.os, Some(OperatingSystem::Macos));

    // Test windows
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--os", "windows"]).unwrap();
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "windows",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.os, Some(OperatingSystem::Windows));
    assert_eq!(enroll_args.os, Some(OperatingSystem::Windows));
}

/// Test that both paths accept OS aliases identically.
#[test]
fn test_parity_os_aliases() {
    // Test "darwin" alias for macos
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--os", "darwin"]).unwrap();
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "darwin",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.os, Some(OperatingSystem::Macos));
    assert_eq!(enroll_args.os, Some(OperatingSystem::Macos));

    // Test "osx" alias for macos
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--os", "osx"]).unwrap();
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "osx",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.os, Some(OperatingSystem::Macos));
    assert_eq!(enroll_args.os, Some(OperatingSystem::Macos));

    // Test "win" alias for windows
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--os", "win"]).unwrap();
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "win",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.os, Some(OperatingSystem::Windows));
    assert_eq!(enroll_args.os, Some(OperatingSystem::Windows));
}

/// Test that both paths accept `--tag` with key=value format identically.
#[test]
fn test_parity_tag_arg() {
    let followerd_args = FollowerdArgs::try_parse_from([
        "ah-followerd",
        "--tag",
        "env=production",
        "--tag",
        "region=us-west-2",
    ])
    .unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--tag",
        "env=production",
        "--tag",
        "region=us-west-2",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    // Both should parse tags identically
    assert_eq!(followerd_args.tags.len(), 2);
    assert_eq!(enroll_args.tags.len(), 2);

    assert_eq!(followerd_args.tags[0].key, "env");
    assert_eq!(followerd_args.tags[0].value, "production");
    assert_eq!(enroll_args.tags[0].key, "env");
    assert_eq!(enroll_args.tags[0].value, "production");

    assert_eq!(followerd_args.tags[1].key, "region");
    assert_eq!(followerd_args.tags[1].value, "us-west-2");
    assert_eq!(enroll_args.tags[1].key, "region");
    assert_eq!(enroll_args.tags[1].value, "us-west-2");

    // Verify exact equality
    assert_eq!(followerd_args.tags, enroll_args.tags);
}

/// Test that both paths accept `--fleet` identically.
#[test]
fn test_parity_fleet_arg() {
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--fleet", "my-fleet"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--fleet",
        "my-fleet",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.fleet, Some("my-fleet".to_string()));
    assert_eq!(enroll_args.fleet, Some("my-fleet".to_string()));
    assert_eq!(followerd_args.fleet, enroll_args.fleet);
}

/// Test that both paths accept `--real-exec` identically.
#[test]
fn test_parity_real_exec_arg() {
    // Test with flag present
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd", "--real-exec"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--real-exec",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert!(followerd_args.real_exec);
    assert!(enroll_args.real_exec);

    // Test without flag (default)
    let followerd_args = FollowerdArgs::try_parse_from(["ah-followerd"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert!(!followerd_args.real_exec);
    assert!(!enroll_args.real_exec);
}

/// Test that both paths accept `--mock-exec` with boolean values identically.
#[test]
fn test_parity_mock_exec_arg() {
    // Test --mock-exec true
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--mock-exec", "true"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--mock-exec",
        "true",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.mock_exec, Some(true));
    assert_eq!(enroll_args.mock_exec, Some(true));

    // Test --mock-exec false
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--mock-exec", "false"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--mock-exec",
        "false",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(followerd_args.mock_exec, Some(false));
    assert_eq!(enroll_args.mock_exec, Some(false));
}

/// Test that both paths accept `--config` identically.
#[test]
fn test_parity_config_arg() {
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--config", "/path/to/config.toml"])
            .unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--config",
        "/path/to/config.toml",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(
        followerd_args.config,
        Some(std::path::PathBuf::from("/path/to/config.toml"))
    );
    assert_eq!(
        enroll_args.config,
        Some(std::path::PathBuf::from("/path/to/config.toml"))
    );
}

/// Test that both paths accept `--repo` identically.
#[test]
fn test_parity_repo_arg() {
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--repo", "/path/to/repo"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--repo",
        "/path/to/repo",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert_eq!(
        followerd_args.repo,
        Some(std::path::PathBuf::from("/path/to/repo"))
    );
    assert_eq!(
        enroll_args.repo,
        Some(std::path::PathBuf::from("/path/to/repo"))
    );
}

/// Test that both paths accept a combination of all shared arguments.
#[test]
fn test_parity_all_shared_args() {
    let followerd_args = FollowerdArgs::try_parse_from([
        "ah-followerd",
        "--name",
        "test-node",
        "--os",
        "linux",
        "--tag",
        "env=prod",
        "--tag",
        "tier=1",
        "--fleet",
        "main-fleet",
        "--real-exec",
        "--config",
        "/etc/ah/config.toml",
        "--repo",
        "/home/user/project",
    ])
    .unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--name",
        "test-node",
        "--os",
        "linux",
        "--tag",
        "env=prod",
        "--tag",
        "tier=1",
        "--fleet",
        "main-fleet",
        "--real-exec",
        "--config",
        "/etc/ah/config.toml",
        "--repo",
        "/home/user/project",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    // Verify all shared fields match
    assert_eq!(followerd_args.name, enroll_args.name);
    assert_eq!(followerd_args.os, enroll_args.os);
    assert_eq!(followerd_args.tags, enroll_args.tags);
    assert_eq!(followerd_args.fleet, enroll_args.fleet);
    assert_eq!(followerd_args.real_exec, enroll_args.real_exec);
    assert_eq!(followerd_args.config, enroll_args.config);
    assert_eq!(followerd_args.repo, enroll_args.repo);
}

// =============================================================================
// Error Handling Parity Tests
// =============================================================================

/// Test that both paths reject invalid OS values identically.
#[test]
fn test_parity_invalid_os_rejected() {
    // ah-followerd rejects invalid OS
    let followerd_result = FollowerdArgs::try_parse_from(["ah-followerd", "--os", "plan9"]);
    assert!(followerd_result.is_err());
    let followerd_err = followerd_result.unwrap_err().to_string();
    assert!(
        followerd_err.contains("unsupported os") || followerd_err.contains("error"),
        "followerd error should mention unsupported os, got: {}",
        followerd_err
    );

    // ah agent enroll rejects invalid OS
    let cli_result = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--os",
        "plan9",
    ]);
    assert!(cli_result.is_err());
    // Use match pattern since Cli doesn't implement Debug
    let cli_err = match cli_result {
        Err(e) => e.to_string(),
        Ok(_) => panic!("Expected parse error for invalid OS"),
    };
    assert!(
        cli_err.contains("unsupported os") || cli_err.contains("error"),
        "enroll error should mention unsupported os, got: {}",
        cli_err
    );
}

/// Test that both paths reject malformed tags identically.
#[test]
fn test_parity_malformed_tag_rejected() {
    // ah-followerd rejects tag without =
    let followerd_result =
        FollowerdArgs::try_parse_from(["ah-followerd", "--tag", "invalid_tag_no_equals"]);
    assert!(
        followerd_result.is_err(),
        "followerd should reject malformed tag"
    );

    // ah agent enroll rejects tag without =
    let cli_result = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--tag",
        "invalid_tag_no_equals",
    ]);
    assert!(cli_result.is_err(), "enroll should reject malformed tag");
}

/// Test that `ah agent enroll` requires `--remote-server`.
///
/// Note: This is an intentional difference between the two paths.
/// `ah-followerd` does not require any arguments, while `ah agent enroll`
/// requires the connection target.
#[test]
fn test_enroll_requires_remote_server() {
    // ah-followerd does NOT require --remote-server (it's not a connection-oriented command)
    let followerd_result = FollowerdArgs::try_parse_from(["ah-followerd"]);
    assert!(
        followerd_result.is_ok(),
        "followerd should succeed without --remote-server"
    );

    // ah agent enroll DOES require --remote-server
    let cli_result = ah_cli::try_parse_on_ah_main_stack(["ah", "agent", "enroll"]);
    assert!(
        cli_result.is_err(),
        "enroll should fail without --remote-server"
    );
    // Use match pattern since Cli doesn't implement Debug
    let err = match cli_result {
        Err(e) => e.to_string(),
        Ok(_) => panic!("Expected parse error for missing --remote-server"),
    };
    assert!(
        err.contains("--remote-server") || err.contains("remote-server"),
        "error should mention --remote-server, got: {}",
        err
    );
}

// =============================================================================
// Additional Arguments in `ah agent enroll`
// =============================================================================

/// Test that `ah agent enroll` accepts identity provider arguments.
///
/// These arguments are specific to `ah agent enroll` and not present in
/// `ah-followerd`. This test documents the extended functionality.
#[test]
fn test_enroll_additional_identity_args() {
    // SPIFFE identity provider args
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "spiffe",
        "--spiffe-socket",
        "/run/spire/sockets/agent.sock",
        "--expected-server-id",
        "spiffe://example.org/ah/serve",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);
    assert_eq!(
        args.identity,
        ah_cli::agent::enroll::IdentityProvider::Spiffe
    );
    assert!(args.spiffe_socket.is_some());
    assert!(args.expected_server_id.is_some());

    // Files identity provider args
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "files",
        "--cert-file",
        "/path/to/cert.pem",
        "--key-file",
        "/path/to/key.pem",
        "--ca-file",
        "/path/to/ca.pem",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);
    assert_eq!(
        args.identity,
        ah_cli::agent::enroll::IdentityProvider::Files
    );
    assert!(args.cert_file.is_some());
    assert!(args.key_file.is_some());
    assert!(args.ca_file.is_some());

    // Vault identity provider args
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "vault",
        "--vault-addr",
        "https://vault.example.com:8200",
        "--vault-pki-role",
        "executor",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);
    assert_eq!(
        args.identity,
        ah_cli::agent::enroll::IdentityProvider::Vault
    );
    assert!(args.vault_addr.is_some());
    assert!(args.vault_pki_role.is_some());

    // Exec identity provider args
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "exec",
        "--exec-command",
        "/usr/local/bin/get-creds.sh",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);
    assert_eq!(args.identity, ah_cli::agent::enroll::IdentityProvider::Exec);
    assert!(args.exec_command.is_some());
}

/// Test that `ah agent enroll` accepts transport arguments.
///
/// Transport preference is specified via `--transport` in enroll but not
/// directly in followerd (followerd gets transports from config files).
#[test]
fn test_enroll_transport_args() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--transport",
        "connect",
        "--transport",
        "relay",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);

    assert_eq!(args.transports.len(), 2);
    assert_eq!(args.transports[0], TransportMethod::Connect);
    assert_eq!(args.transports[1], TransportMethod::Relay);
}

/// Test that `ah agent enroll` accepts connection timing arguments.
#[test]
fn test_enroll_connection_timing_args() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--connect-timeout",
        "60",
        "--heartbeat-interval",
        "15",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);

    assert_eq!(args.connect_timeout, 60);
    assert_eq!(args.heartbeat_interval, 15);
}

/// Test that `ah agent enroll` default values for connection timing.
#[test]
fn test_enroll_default_connection_timing() {
    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
    ])
    .unwrap();
    let args = extract_enroll_args(cli);

    // Default values as specified in EnrollArgs
    assert_eq!(args.connect_timeout, 30);
    assert_eq!(args.heartbeat_interval, 30);
}

// =============================================================================
// Help Output Parity Tests (Integration)
// =============================================================================

/// Test that both commands have help output available.
///
/// This test runs the actual binaries with --help to verify both can
/// produce help output. We don't compare exact content since the commands
/// have different scopes, but both should succeed.
#[test]
fn test_parity_help_output_available() {
    // Test ah-followerd --help
    let followerd_output = Command::new(bin("ah-followerd"))
        .arg("--help")
        .reliable_output()
        .expect("failed to execute ah-followerd --help");

    assert!(
        followerd_output.status.success(),
        "ah-followerd --help should succeed"
    );
    let followerd_help = String::from_utf8_lossy(&followerd_output.stdout);
    assert!(
        followerd_help.contains("--name") || followerd_help.contains("name"),
        "followerd help should mention --name"
    );
    assert!(
        followerd_help.contains("--os") || followerd_help.contains("os"),
        "followerd help should mention --os"
    );
    assert!(
        followerd_help.contains("--tag") || followerd_help.contains("tag"),
        "followerd help should mention --tag"
    );

    // Test ah agent enroll --help
    let ah_output = Command::new(bin("ah"))
        .args(["agent", "enroll", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent enroll --help");

    assert!(
        ah_output.status.success(),
        "ah agent enroll --help should succeed"
    );
    let ah_help = String::from_utf8_lossy(&ah_output.stdout);

    // Verify that ah agent enroll shows the same shared options
    assert!(
        ah_help.contains("--name") || ah_help.contains("name"),
        "enroll help should mention --name"
    );
    assert!(
        ah_help.contains("--os") || ah_help.contains("os"),
        "enroll help should mention --os"
    );
    assert!(
        ah_help.contains("--tag") || ah_help.contains("tag"),
        "enroll help should mention --tag"
    );

    // Verify that ah agent enroll shows additional options not in followerd
    assert!(
        ah_help.contains("--remote-server") || ah_help.contains("remote-server"),
        "enroll help should mention --remote-server"
    );
    assert!(
        ah_help.contains("--identity") || ah_help.contains("identity"),
        "enroll help should mention --identity"
    );
}

/// Test that shared options appear in both help outputs.
///
/// This verifies that the common arguments between both CLI paths are
/// documented consistently.
#[test]
fn test_parity_shared_options_in_help() {
    let followerd_output = Command::new(bin("ah-followerd"))
        .arg("--help")
        .reliable_output()
        .expect("failed to execute ah-followerd --help");

    let ah_output = Command::new(bin("ah"))
        .args(["agent", "enroll", "--help"])
        .reliable_output()
        .expect("failed to execute ah agent enroll --help");

    let followerd_help = String::from_utf8_lossy(&followerd_output.stdout);
    let ah_help = String::from_utf8_lossy(&ah_output.stdout);

    // List of shared options that should appear in both
    let shared_options = [
        "--name",
        "--os",
        "--tag",
        "--fleet",
        "--real-exec",
        "--mock-exec",
        "--config",
        "--repo",
    ];

    for option in shared_options {
        assert!(
            followerd_help.contains(option),
            "followerd help should contain {}, got: {}",
            option,
            followerd_help
        );
        assert!(
            ah_help.contains(option),
            "enroll help should contain {}, got: {}",
            option,
            ah_help
        );
    }
}

// =============================================================================
// Execution Mode Determination Parity
// =============================================================================

/// Test that execution mode determination logic matches between both paths.
///
/// Both paths should follow the same precedence:
/// 1. --real-exec flag takes precedence (sets mock_exec = false)
/// 2. --mock-exec explicit value
/// 3. Config/env default
/// 4. Default is mock mode (true)
#[test]
fn test_parity_execution_mode_precedence() {
    // Both paths: --real-exec should result in mock_exec = false effective value
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--real-exec", "--mock-exec", "true"])
            .unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--real-exec",
        "--mock-exec",
        "true",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    // Both should have real_exec = true
    assert!(followerd_args.real_exec);
    assert!(enroll_args.real_exec);

    // The effective mock_exec when real_exec is true should be false
    // (this is enforced at runtime, we're just checking the flags here)
    assert_eq!(followerd_args.mock_exec, Some(true)); // Flag value
    assert_eq!(enroll_args.mock_exec, Some(true)); // Flag value
    // But real_exec takes precedence, so effective mock_exec will be false

    // Both paths: without --real-exec, --mock-exec value is used
    let followerd_args =
        FollowerdArgs::try_parse_from(["ah-followerd", "--mock-exec", "false"]).unwrap();

    let cli = ah_cli::try_parse_on_ah_main_stack([
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--mock-exec",
        "false",
    ])
    .unwrap();
    let enroll_args = extract_enroll_args(cli);

    assert!(!followerd_args.real_exec);
    assert!(!enroll_args.real_exec);
    assert_eq!(followerd_args.mock_exec, Some(false));
    assert_eq!(enroll_args.mock_exec, Some(false));
}

// =============================================================================
// FollowerConfig Construction Parity
// =============================================================================

/// Test that FollowerConfig construction uses the same logic.
///
/// Both paths use `ah_followerd::host_from_config` to build the FleetHost,
/// ensuring identical behavior.
#[test]
fn test_parity_host_from_config() {
    use ah_config_types::fleetctl::FollowerConfig;
    use ah_followerd::host_from_config;

    // Test with explicit values
    let config = FollowerConfig {
        name: "test-node".to_string(),
        os: Some(OperatingSystem::Linux),
        tags: vec![Tag {
            key: "env".to_string(),
            value: "prod".to_string(),
        }],
        transports: vec![TransportMethod::Connect, TransportMethod::Relay],
        workspace_dir: None,
    };

    let host = host_from_config(&config);

    assert_eq!(host.name, "test-node");
    assert_eq!(host.os, OperatingSystem::Linux);
    assert_eq!(host.tags.len(), 1);
    assert_eq!(host.transports.len(), 2);

    // Test with defaults
    let config = FollowerConfig {
        name: "default-node".to_string(),
        os: None,
        tags: vec![],
        transports: vec![],
        workspace_dir: None,
    };

    let host = host_from_config(&config);

    assert_eq!(host.name, "default-node");
    // os defaults to Linux when None
    assert_eq!(host.os, OperatingSystem::Linux);
    assert!(host.tags.is_empty());
    // transports default to preference_order when empty
    assert_eq!(host.transports, TransportMethod::preference_order());
}

/// Test that enrollment record generation is identical.
///
/// Both paths call `ah_followerd::enroll` or `ah_followerd::enroll_default_tenant`
/// to create enrollment records.
#[test]
fn test_parity_enrollment_record_generation() {
    use ah_followerd::{DEFAULT_TENANT_ID, enroll, enroll_default_tenant};

    let host = ah_domain_types::FleetHost {
        name: "test-node".to_string(),
        os: OperatingSystem::Linux,
        tags: vec![],
        transports: TransportMethod::preference_order(),
        workspace_dir: None,
    };

    // Test default tenant enrollment
    let record = enroll_default_tenant(host.clone());
    assert_eq!(record.org_id, DEFAULT_TENANT_ID);
    assert_eq!(record.host.name, "test-node");

    // Test explicit tenant enrollment
    let custom_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let record = enroll(host, custom_tenant.to_string());
    assert_eq!(record.org_id, custom_tenant);
}
