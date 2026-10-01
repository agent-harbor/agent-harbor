// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M27: Agent Detection Tests
//!
//! This module tests the agent detection functionality, verifying which
//! ACP-capable agents are available in the test environment.

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use anyhow::Result;
use tempfile::TempDir;
use tracing::info;

/// Initialize logging for tests
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Verifies that agent detection returns a valid list without panicking.
#[test]
fn test_detect_available_agents() -> Result<()> {
    init_logging();
    info!("Test: test_detect_available_agents");

    let temp_dir = TempDir::new()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let available = launcher.detect_available_agents();

    info!("Available agents in environment: {:?}", available);

    // We can't assert specific agents are available because it depends
    // on what's installed in the test environment. The method should always
    // return a valid vector (even if empty).
    // No assertion needed - if we got here without panicking, the method works.

    Ok(())
}

/// Tests OpenCode agent availability check without panicking.
#[test]
fn test_check_opencode_available() -> Result<()> {
    init_logging();
    info!("Test: test_check_opencode_available");

    let temp_dir = TempDir::new()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let is_available = launcher.is_agent_available(AgentType::OpenCode);

    info!(
        "OpenCode agent available: {} (binary: {})",
        is_available,
        AgentType::OpenCode.binary_name()
    );

    // Don't assert - just verify the check doesn't panic
    Ok(())
}

/// Tests Codex agent availability check without panicking.
#[test]
fn test_check_codex_available() -> Result<()> {
    init_logging();
    info!("Test: test_check_codex_available");

    let temp_dir = TempDir::new()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let is_available = launcher.is_agent_available(AgentType::Codex);

    info!(
        "Codex agent available: {} (binary: {})",
        is_available,
        AgentType::Codex.binary_name()
    );

    Ok(())
}

/// Tests Claude Code agent availability check without panicking.
#[test]
fn test_check_claude_code_available() -> Result<()> {
    init_logging();
    info!("Test: test_check_claude_code_available");

    let temp_dir = TempDir::new()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let is_available = launcher.is_agent_available(AgentType::ClaudeCode);

    info!(
        "Claude Code agent available: {} (binary: {})",
        is_available,
        AgentType::ClaudeCode.binary_name()
    );

    Ok(())
}

/// Tests Goose agent availability check without panicking.
#[test]
fn test_check_goose_available() -> Result<()> {
    init_logging();
    info!("Test: test_check_goose_available");

    let temp_dir = TempDir::new()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let is_available = launcher.is_agent_available(AgentType::Goose);

    info!(
        "Goose agent available: {} (binary: {})",
        is_available,
        AgentType::Goose.binary_name()
    );

    Ok(())
}

/// Tests MockAgent availability check without panicking.
#[test]
fn test_check_mock_agent_available() -> Result<()> {
    init_logging();
    info!("Test: test_check_mock_agent_available");

    let temp_dir = TempDir::new()?;
    let launcher = AgentLauncher::new(temp_dir.path());

    let is_available = launcher.is_agent_available(AgentType::MockAgent);

    info!(
        "MockAgent available: {} (binary: {})",
        is_available,
        AgentType::MockAgent.binary_name()
    );

    Ok(())
}

/// Verifies AgentType properties (binary names, args, proxy identifiers).
#[test]
fn test_agent_type_properties() {
    init_logging();
    info!("Test: test_agent_type_properties");

    // Test OpenCode
    assert_eq!(AgentType::OpenCode.binary_name(), "opencode-local");
    assert_eq!(AgentType::OpenCode.acp_args(), vec!["acp"]);
    assert_eq!(AgentType::OpenCode.proxy_agent_type(), "opencode");

    // Test Codex
    assert_eq!(AgentType::Codex.binary_name(), "codex-acp");
    assert_eq!(AgentType::Codex.acp_args(), Vec::<&str>::new());
    assert_eq!(AgentType::Codex.proxy_agent_type(), "codex");

    // Test Claude Code
    assert_eq!(AgentType::ClaudeCode.binary_name(), "claude-agent-acp");
    assert_eq!(
        AgentType::ClaudeCode.binary_names(),
        ["claude-agent-acp", "claude-code-acp"]
    );
    assert_eq!(AgentType::ClaudeCode.acp_args(), Vec::<&str>::new());
    assert_eq!(AgentType::ClaudeCode.proxy_agent_type(), "claude-code");

    // Test Goose (uses the goose-local wrapper over the pinned build — see
    // `binary_name`/`binary_names` docs and the rationale in agent_types.rs)
    assert_eq!(AgentType::Goose.binary_name(), "goose-local");
    assert_eq!(AgentType::Goose.acp_args(), vec!["acp"]);
    assert_eq!(AgentType::Goose.proxy_agent_type(), "goose");

    // Test MockAgent (spec-compliant reference implementation)
    assert_eq!(AgentType::MockAgent.binary_name(), "mock-agent");
    assert_eq!(AgentType::MockAgent.acp_args(), Vec::<&str>::new());
    assert_eq!(AgentType::MockAgent.proxy_agent_type(), "mock-agent");
    assert!(AgentType::MockAgent.requires_scenario_arg());
    assert!(!AgentType::MockAgent.requires_proxy());

    info!("All agent type properties verified");
}

/// Verifies agent behavior factory returns correct behaviors per agent type.
#[test]
fn test_agent_behavior_factory() {
    use acp_client_runs_scenario::agent_types::get_agent_behavior;
    use agent_client_protocol::StopReason;

    init_logging();
    info!("Test: test_agent_behavior_factory");

    // Test OpenCode behavior (has known quirks)
    let opencode_behavior = get_agent_behavior(AgentType::OpenCode);
    assert_eq!(
        opencode_behavior.expected_cancellation_stop_reason(),
        StopReason::EndTurn
    );
    assert!(!opencode_behavior.emits_mode_updates());

    // Test Codex behavior (assume spec-compliant for now)
    let codex_behavior = get_agent_behavior(AgentType::Codex);
    assert_eq!(
        codex_behavior.expected_cancellation_stop_reason(),
        StopReason::Cancelled
    );
    assert!(codex_behavior.emits_mode_updates());

    // Test Claude Code behavior (assume spec-compliant for now)
    let claude_behavior = get_agent_behavior(AgentType::ClaudeCode);
    assert_eq!(
        claude_behavior.expected_cancellation_stop_reason(),
        StopReason::Cancelled
    );
    assert!(claude_behavior.emits_mode_updates());

    // Test Goose behavior (assume spec-compliant for now)
    let goose_behavior = get_agent_behavior(AgentType::Goose);
    assert_eq!(
        goose_behavior.expected_cancellation_stop_reason(),
        StopReason::Cancelled
    );
    assert!(goose_behavior.emits_mode_updates());

    // Test MockAgent behavior (spec-compliant reference implementation)
    let mock_behavior = get_agent_behavior(AgentType::MockAgent);
    assert_eq!(
        mock_behavior.expected_cancellation_stop_reason(),
        StopReason::Cancelled
    );
    assert!(mock_behavior.emits_mode_updates());

    info!("All agent behaviors verified");
}
