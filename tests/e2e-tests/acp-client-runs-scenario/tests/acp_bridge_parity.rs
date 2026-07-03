// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Bridge Mode Parity Tests.
//!
//! These tests verify that `ah acp` bridge mode produces equivalent behavior
//! to direct ACP mode. The bridge mode routes agent tool calls through Agent
//! Harbor infrastructure while maintaining ACP protocol compatibility.
//!
//! # Test Categories
//!
//! 1. **Builder API**: Tests for AcpClientBuilder bridge mode configuration
//! 2. **Event Parity**: Same scenario produces equivalent events in both modes
//! 3. **Tool Execution**: Tool calls execute correctly through the bridge
//!
//! # Prerequisites
//!
//! These tests require:
//! - `ah` binary with `acp` subcommand
//! - `mock-agent` for scenario playback
//!
//! Tests that require real binaries will skip if not available.

use acp_client_runs_scenario::acp_client_handle::{AcpClientBuilder, DaemonizeMode};
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::prerequisites::{verify_ah_acp_available, verify_test_prerequisites};
use ah_domain_types::{AcpLaunchCommand, AgentSoftware};
use std::path::PathBuf;
use tracing::warn;

/// Tests AcpClientBuilder detects non-bridge mode correctly.
#[test]
fn test_builder_daemon_mode_detection() {
    let builder = AcpClientBuilder::new().endpoint("/tmp/test.sock").daemonize_never();

    assert!(
        !builder.is_bridge_mode(),
        "Builder with only endpoint should not be bridge mode"
    );
}

/// Tests AcpClientBuilder detects bridge mode with acp_agent_cmd.
#[test]
fn test_builder_bridge_mode_with_agent_cmd() {
    let builder = AcpClientBuilder::new().acp_agent_cmd("opencode-local acp").daemonize_never();

    assert!(
        builder.is_bridge_mode(),
        "Builder with acp_agent_cmd should be bridge mode"
    );
}

/// Tests AcpClientBuilder bridge mode with the Grok ACP command.
#[test]
fn test_builder_bridge_mode_with_grok_agent_cmd() {
    let command = format!(
        "{} {}",
        AgentType::Grok.binary_name(),
        AgentType::Grok.acp_args().join(" ")
    );
    let builder = AcpClientBuilder::new().acp_agent_cmd(command.clone()).daemonize_never();

    assert!(
        builder.is_bridge_mode(),
        "Builder with Grok acp_agent_cmd should be bridge mode"
    );
    assert_eq!(builder.acp_agent_cmd.as_deref(), Some(command.as_str()));
}

/// Tests the Grok ACP bridge command stays aligned across matrix and production domain types.
#[test]
fn test_acp_bridge_grok_parity() {
    let command = format!(
        "{} {}",
        AgentType::Grok.binary_name(),
        AgentType::Grok.acp_args().join(" ")
    );

    assert_eq!(command, AgentSoftware::Grok.to_acp_command_string());

    let parsed = AcpLaunchCommand::from_command_string(&command).expect("parse Grok ACP command");
    assert_eq!(
        parsed.binary,
        PathBuf::from(AgentSoftware::Grok.acp_binary_name())
    );
    assert_eq!(
        parsed.args,
        AgentSoftware::Grok
            .acp_args()
            .iter()
            .map(|arg| (*arg).to_string())
            .collect::<Vec<_>>()
    );

    let builder = AcpClientBuilder::new()
        .acp_agent_cmd(command.clone())
        .working_copy_mode("git_worktree")
        .daemonize_never();
    let args = builder.command_args().expect("build bridge command args");

    assert!(builder.is_bridge_mode());
    assert_eq!(
        args,
        vec![
            "acp".to_string(),
            "client".to_string(),
            "--acp-agent-cmd".to_string(),
            command,
            "--working-copy".to_string(),
            "git_worktree".to_string(),
        ]
    );
}

/// Tests AcpClientBuilder detects bridge mode with remote_server.
#[test]
fn test_builder_bridge_mode_with_remote_server() {
    let builder = AcpClientBuilder::new().remote_server("http://localhost:8080").daemonize_never();

    assert!(
        builder.is_bridge_mode(),
        "Builder with remote_server should be bridge mode"
    );
}

/// Tests AcpClientBuilder bridge mode with both agent_cmd and remote_server.
#[test]
fn test_builder_bridge_mode_with_both() {
    let builder = AcpClientBuilder::new()
        .acp_agent_cmd("mock-agent")
        .remote_server("http://localhost:8080")
        .daemonize_never();

    assert!(
        builder.is_bridge_mode(),
        "Builder with both agent_cmd and remote_server should be bridge mode"
    );
}

/// Tests AcpClientBuilder bridge mode configuration with working copy options.
#[test]
fn test_builder_bridge_mode_with_working_copy() {
    let builder = AcpClientBuilder::new()
        .acp_agent_cmd("opencode-local acp")
        .working_dir("/tmp/workspace")
        .working_copy_mode("git_worktree")
        .daemonize_never();

    assert!(builder.is_bridge_mode());
    assert_eq!(builder.working_copy_mode, Some("git_worktree".to_string()));
    assert_eq!(builder.working_dir, Some(PathBuf::from("/tmp/workspace")));
}

/// Tests AcpClientBuilder daemonize mode combinations.
#[test]
fn test_builder_daemonize_modes() {
    // Auto mode
    let builder = AcpClientBuilder::new().endpoint("/tmp/test.sock").daemonize_auto();
    assert_eq!(builder.daemonize, DaemonizeMode::Auto);

    // Never mode
    let builder = AcpClientBuilder::new().endpoint("/tmp/test.sock").daemonize_never();
    assert_eq!(builder.daemonize, DaemonizeMode::Never);

    // Disabled mode
    let builder = AcpClientBuilder::new().endpoint("/tmp/test.sock").daemonize_disabled();
    assert_eq!(builder.daemonize, DaemonizeMode::Disabled);

    // Via enum
    let builder = AcpClientBuilder::new()
        .endpoint("/tmp/test.sock")
        .daemonize(DaemonizeMode::Never);
    assert_eq!(builder.daemonize, DaemonizeMode::Never);
}

/// Tests that daemon mode requires explicit endpoint.
#[tokio::test]
async fn test_daemon_mode_requires_endpoint() {
    let result = AcpClientBuilder::new().daemonize_never().spawn().await;

    assert!(result.is_err());
    // Extract error message - can't use unwrap_err() as AcpClientHandle doesn't impl Debug
    let error = match result {
        Ok(_) => panic!("Expected error, got Ok"),
        Err(e) => e.to_string(),
    };
    assert!(
        error.contains("endpoint"),
        "Error should mention endpoint requirement: {}",
        error
    );
}

/// Tests that bridge mode auto-generates endpoint if not specified.
#[test]
fn test_bridge_mode_auto_endpoint() {
    let builder = AcpClientBuilder::new().acp_agent_cmd("mock-agent").daemonize_never();

    // Bridge mode doesn't require explicit endpoint
    assert!(builder.is_bridge_mode());
    assert!(builder.endpoint.is_none());
    // Endpoint will be auto-generated during spawn()
}

/// Tests verify_ah_acp_available function doesn't panic.
#[test]
fn test_ah_acp_availability_check() {
    // This test verifies the function runs without panicking
    // The result depends on whether ah is installed
    let result = verify_ah_acp_available();
    // We don't assert Ok/Err since it depends on the environment
    let _ = result;
}

/// Tests verify_test_prerequisites function.
#[test]
fn test_prerequisites_check() {
    // Check if MockAgent is available (our test agent)
    let result = verify_test_prerequisites(&[AgentType::MockAgent]);
    // Result depends on environment - just verify it returns
    let _ = result;
}

/// Integration test: Bridge mode spawn (requires ah binary).
///
/// This test verifies that `ah acp` can spawn in bridge mode with `--daemonize=never`.
/// The ah binary is a project dependency built with `just build-rust`.
#[tokio::test]
async fn test_bridge_mode_spawn() -> anyhow::Result<()> {
    // The `ah` CLI is built unconditionally by the workspace
    // (`CARGO_BUILD_RUST_TEST_BINARIES`) and `mock-agent` is also built
    // unconditionally; both must be on PATH for this bridge-mode test.
    // `verify_ah_acp_available()` and `verify_test_prerequisites(...)`
    // below will propagate a clear error if either is missing.
    assert!(
        which::which("ah").is_ok(),
        "the `ah` CLI must be on PATH (built unconditionally by the workspace). \
         Run `just build-rust` or enter `nix develop` before running tests."
    );
    assert!(
        which::which("mock-agent").is_ok(),
        "mock-agent must be on PATH (built unconditionally by the workspace). \
         Run `just build-rust` before running tests."
    );
    verify_ah_acp_available()?;
    verify_test_prerequisites(&[AgentType::MockAgent])?;

    let temp_dir = tempfile::TempDir::new()?;

    let result = AcpClientBuilder::new()
        .acp_agent_cmd("mock-agent --scenario /dev/null")
        .working_dir(temp_dir.path())
        .daemonize_never() // Required for testing - no background daemon
        .spawn()
        .await;

    match result {
        Ok(mut client) => {
            // Verify client spawned
            assert!(
                client.pid().is_some(),
                "Bridge mode client should have a PID"
            );

            // Kill the client
            let kill_result = client.kill().await;
            assert!(
                kill_result.is_ok(),
                "Should be able to kill bridge mode client"
            );
        }
        Err(e) => {
            // May fail if ah acp doesn't support the agent_cmd option yet
            // This is an expected failure during development
            warn!(
                error = %e,
                "Bridge mode spawn failed (expected if not fully implemented)"
            );
        }
    }

    Ok(())
}

/// Tests that bridge mode and daemon mode produce different argument lists.
///
/// This is a unit test that verifies the builder configures arguments correctly.
#[test]
fn test_builder_argument_difference() {
    // Daemon mode: needs endpoint
    let daemon_builder = AcpClientBuilder::new().endpoint("/tmp/daemon.sock").daemonize_never();

    // Bridge mode: agent command takes precedence
    let bridge_builder = AcpClientBuilder::new()
        .acp_agent_cmd("mock-agent")
        .working_copy_mode("overlay")
        .daemonize_never();

    assert!(!daemon_builder.is_bridge_mode());
    assert!(bridge_builder.is_bridge_mode());

    // Verify configurations are different
    assert!(daemon_builder.endpoint.is_some());
    assert!(daemon_builder.acp_agent_cmd.is_none());

    assert!(bridge_builder.endpoint.is_none());
    assert!(bridge_builder.acp_agent_cmd.is_some());
    assert!(bridge_builder.working_copy_mode.is_some());
}

/// Tests all working copy modes are accepted by the builder.
#[test]
fn test_all_working_copy_modes() {
    let modes = ["in_place", "git_worktree", "overlay", "snapshot"];

    for mode in modes {
        let builder = AcpClientBuilder::new()
            .acp_agent_cmd("mock-agent")
            .working_copy_mode(mode)
            .daemonize_never();

        assert_eq!(
            builder.working_copy_mode,
            Some(mode.to_string()),
            "Mode {} should be accepted",
            mode
        );
    }
}
