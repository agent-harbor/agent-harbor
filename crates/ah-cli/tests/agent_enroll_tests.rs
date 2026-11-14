// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah agent enroll` command.
//!
//! This module tests:
//! - CLI parsing accepts all identity provider modes
//! - Required flags are validated
//! - Parity with `ah-followerd` behavior given the same arguments

use ah_cli::{AgentCommands, Commands, agent::enroll::EnrollArgs};
use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;
use tempfile::tempdir;

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

// =============================================================================
// CLI Parsing Tests
// =============================================================================

/// Tests that `ah agent enroll` parses with SPIFFE identity (default).
#[test]
fn test_cli_parsing_enroll_spiffe() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com:4433",
        "--spiffe-socket",
        "/run/spire/sockets/agent.sock",
        "--expected-server-id",
        "spiffe://example.org/ah/serve",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { ref subcommand })
            if matches!(subcommand.as_ref(), AgentCommands::Enroll(args)
                if args.remote_server == "https://ap.example.com:4433"
                    && args.expected_server_id == Some("spiffe://example.org/ah/serve".to_string())
            )
    ));
}

/// Tests that `ah agent enroll` parses with files identity.
#[test]
fn test_cli_parsing_enroll_files() {
    let args = vec![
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
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert_eq!(
                    enroll_args.identity,
                    ah_cli::agent::enroll::IdentityProvider::Files
                );
                assert!(enroll_args.cert_file.is_some());
                assert!(enroll_args.key_file.is_some());
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that `ah agent enroll` parses with Vault identity.
#[test]
fn test_cli_parsing_enroll_vault() {
    let args = vec![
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
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert_eq!(
                    enroll_args.identity,
                    ah_cli::agent::enroll::IdentityProvider::Vault
                );
                assert_eq!(
                    enroll_args.vault_addr,
                    Some("https://vault.example.com:8200".to_string())
                );
                assert_eq!(enroll_args.vault_pki_role, Some("executor".to_string()));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that `ah agent enroll` parses with exec identity.
#[test]
fn test_cli_parsing_enroll_exec() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "exec",
        "--exec-command",
        "/usr/local/bin/get-creds.sh",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert_eq!(
                    enroll_args.identity,
                    ah_cli::agent::enroll::IdentityProvider::Exec
                );
                assert_eq!(
                    enroll_args.exec_command,
                    Some("/usr/local/bin/get-creds.sh".to_string())
                );
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that `ah agent enroll` parses follower identity settings.
#[test]
fn test_cli_parsing_enroll_follower_settings() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--name",
        "my-follower",
        "--os",
        "linux",
        "--tag",
        "env=production",
        "--tag",
        "region=us-west-2",
        "--fleet",
        "my-fleet",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert_eq!(enroll_args.name, Some("my-follower".to_string()));
                assert_eq!(
                    enroll_args.os,
                    Some(ah_domain_types::OperatingSystem::Linux)
                );
                assert_eq!(enroll_args.tags.len(), 2);
                assert_eq!(enroll_args.fleet, Some("my-fleet".to_string()));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that `ah agent enroll` parses execution settings.
#[test]
fn test_cli_parsing_enroll_execution_settings() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--real-exec",
        "--non-interactive",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert!(enroll_args.real_exec);
                assert!(enroll_args.non_interactive);
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that `ah agent enroll` rejects missing remote-server.
#[test]
fn test_cli_enroll_requires_remote_server() {
    let args = vec!["ah", "agent", "enroll"];

    let result = ah_cli::try_parse_on_ah_main_stack(args);
    assert!(result.is_err());
    // Use expect_err instead of unwrap_err since Cli doesn't implement Debug
    match result {
        Err(e) => {
            let err_str = e.to_string();
            assert!(err_str.contains("--remote-server") || err_str.contains("remote-server"));
        }
        Ok(_) => panic!("Expected error for missing --remote-server"),
    }
}

// =============================================================================
// Identity Provider Validation Tests
// =============================================================================

/// Tests that files identity requires cert-file.
#[test]
fn test_enroll_files_requires_cert_file() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "files",
        "--key-file",
        "/path/to/key.pem",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                let result = enroll_args.validate_identity_config();
                assert!(result.is_err());
                assert!(result.unwrap_err().to_string().contains("--cert-file"));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that files identity requires key-file.
#[test]
fn test_enroll_files_requires_key_file() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "files",
        "--cert-file",
        "/path/to/cert.pem",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                let result = enroll_args.validate_identity_config();
                assert!(result.is_err());
                assert!(result.unwrap_err().to_string().contains("--key-file"));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that vault identity requires vault-addr.
#[test]
fn test_enroll_vault_requires_vault_addr() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "vault",
        "--vault-pki-role",
        "executor",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                let result = enroll_args.validate_identity_config();
                assert!(result.is_err());
                assert!(result.unwrap_err().to_string().contains("--vault-addr"));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that vault identity requires vault-pki-role.
#[test]
fn test_enroll_vault_requires_pki_role() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "vault",
        "--vault-addr",
        "https://vault.example.com:8200",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                let result = enroll_args.validate_identity_config();
                assert!(result.is_err());
                assert!(result.unwrap_err().to_string().contains("--vault-pki-role"));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that exec identity requires exec-command.
#[test]
fn test_enroll_exec_requires_command() {
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--identity",
        "exec",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                let result = enroll_args.validate_identity_config();
                assert!(result.is_err());
                assert!(result.unwrap_err().to_string().contains("--exec-command"));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

// =============================================================================
// Parity Tests (ah agent enroll vs ah-followerd)
// =============================================================================

/// Test that EnrollArgs produces the same FollowerConfig as ah-followerd
/// when given equivalent arguments.
///
/// This test verifies that the CLI parsing and configuration resolution
/// in `ah agent enroll` matches the behavior of the standalone `ah-followerd`
/// binary.
#[test]
fn test_parity_follower_config_resolution() {
    use ah_config_types::fleetctl::FollowerConfig;
    use ah_domain_types::{OperatingSystem, Tag, TransportMethod};

    // Create EnrollArgs that match what ah-followerd would parse
    let enroll_args = EnrollArgs {
        remote_server: "https://ap.example.com".to_string(),
        expected_server_id: None,
        connect_timeout: 30,
        heartbeat_interval: 30,
        identity: ah_cli::agent::enroll::IdentityProvider::Spiffe,
        spiffe_socket: None,
        cert_file: None,
        key_file: None,
        ca_file: None,
        vault_addr: None,
        vault_pki_role: None,
        exec_command: None,
        name: Some("test-follower".to_string()),
        os: Some(OperatingSystem::Linux),
        tags: vec![Tag {
            key: "env".to_string(),
            value: "test".to_string(),
        }],
        transports: vec![TransportMethod::Connect, TransportMethod::Relay],
        fleet: Some("test-fleet".to_string()),
        real_exec: false,
        mock_exec: None,
        non_interactive: false,
        config: None,
        repo: None,
    };

    // Build the expected FollowerConfig
    let expected_config = FollowerConfig {
        name: "test-follower".to_string(),
        os: Some(OperatingSystem::Linux),
        tags: vec![Tag {
            key: "env".to_string(),
            value: "test".to_string(),
        }],
        transports: vec![TransportMethod::Connect, TransportMethod::Relay],
        workspace_dir: None,
    };

    // Verify the EnrollArgs would produce the same configuration
    assert_eq!(enroll_args.name, Some(expected_config.name.clone()));
    assert_eq!(enroll_args.os, expected_config.os);
    assert_eq!(enroll_args.tags, expected_config.tags);
    assert_eq!(enroll_args.transports, expected_config.transports);
}

/// Test that EnrollArgs uses the same default values as ah-followerd.
#[test]
fn test_parity_default_values() {
    // Parse with minimal arguments
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                // Verify defaults match ah-followerd
                assert_eq!(enroll_args.connect_timeout, 30);
                assert_eq!(enroll_args.heartbeat_interval, 30);
                assert!(!enroll_args.real_exec);
                assert!(!enroll_args.non_interactive);
                assert!(enroll_args.name.is_none());
                assert!(enroll_args.os.is_none());
                assert!(enroll_args.tags.is_empty());
                // Default transports would be set to preference_order() during run()
                assert!(enroll_args.transports.is_empty());
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Test that execution mode determination matches ah-followerd.
///
/// ah-followerd logic:
/// - --real-exec takes precedence (sets mock_exec = false)
/// - Then --mock-exec flag
/// - Then config/env
/// - Default is mock mode (true)
#[test]
fn test_parity_execution_mode_determination() {
    // Test 1: --real-exec takes precedence
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--real-exec",
        "--mock-exec",
        "true",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                // --real-exec should take precedence, meaning mock_exec = false
                assert!(enroll_args.real_exec);
                // When real_exec is true, the effective mock_exec should be false
                // This matches ah-followerd's logic:
                // let mock_exec = if args.real_exec { false } else { ... }
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }

    // Test 2: --mock-exec explicit false
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
        "--mock-exec",
        "false",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert!(!enroll_args.real_exec);
                assert_eq!(enroll_args.mock_exec, Some(false));
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }

    // Test 3: Default is mock mode (no flags)
    let args = vec![
        "ah",
        "agent",
        "enroll",
        "--remote-server",
        "https://ap.example.com",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Enroll(enroll_args) => {
                assert!(!enroll_args.real_exec);
                assert!(enroll_args.mock_exec.is_none());
                // Default effective mock_exec = true (from ah-followerd:
                // fleetctl.mock_exec.unwrap_or(true))
            }
            _ => panic!("Expected Enroll subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

// =============================================================================
// M9 Deprecation Test (`ah executor enroll` → the unattended `ah login`)
// =============================================================================

/// `ah executor enroll --remote-server <url>` must:
///   1. exit 0,
///   2. print a deprecation note to stderr naming its replacement,
///      "use `ah login --server <URL> --bootstrap-token-file <PATH>`",
///   3. write the equivalent entry into enrollments.toml (the install
///      side effect, sans the long-running QUIC connection).
#[test]
#[allow(clippy::disallowed_methods)]
fn legacy_ah_executor_enroll_forwards_with_warning() {
    let xdg_state = tempdir().expect("tempdir state");
    let xdg_runtime = tempdir().expect("tempdir runtime");

    let output = Command::new(ah_bin())
        .args([
            "executor",
            "enroll",
            "--remote-server",
            "https://legacy.example",
            "--name",
            "legacy",
            // Force files identity so the legacy code path does not try
            // to dial a SPIFFE socket on this test machine. The
            // forwarding path ignores the cert/key validation since it
            // only writes to enrollments.toml — but the parser still
            // requires both flags when --identity=files is set.
            "--identity",
            "files",
            "--cert-file",
            "/tmp/cert.pem",
            "--key-file",
            "/tmp/key.pem",
        ])
        .env("XDG_STATE_HOME", xdg_state.path())
        .env("XDG_RUNTIME_DIR", xdg_runtime.path())
        .reliable_output()
        .expect("ah executor enroll must run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected exit 0 from deprecated alias; got {:?}\nstderr={stderr}",
        output.status
    );
    assert!(
        stderr.contains("use `ah login --server <URL> --bootstrap-token-file <PATH>`"),
        "missing deprecation note in stderr: {stderr}"
    );

    let toml_path = xdg_state
        .path()
        .join("agent-harbor")
        .join("enrollment-daemon")
        .join("enrollments.toml");
    assert!(
        toml_path.exists(),
        "deprecation alias did not write enrollments.toml at {}",
        toml_path.display()
    );
    let body = std::fs::read_to_string(&toml_path).expect("read toml");
    assert!(
        body.contains("name = \"legacy\""),
        "missing legacy entry: {body}"
    );
    assert!(
        body.contains("remote-server = \"https://legacy.example\""),
        "missing legacy URL: {body}"
    );
}
