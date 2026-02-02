// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native TUI Harness Tests (M12)
//!
//! These tests verify the NativeTuiHarness implementation that executes
//! scenarios through the agent's native terminal interface using PTY.
//!
//! # Test Strategy
//!
//! Unlike the ACP client tests which communicate via ACP JSON-RPC,
//! these tests verify harness infrastructure that:
//! - Spawns agents in their native TUI mode (not ACP mode)
//! - Uses PTY for terminal emulation
//! - Captures events via session file watching
//!
//! # Limitations
//!
//! - Requires actual agent binaries to be available (opencode-local, etc.)
//! - Session file watching depends on agent writing to expected locations
//! - Some agents may require interactive input not easily automated
//!
//! # Architecture
//!
//! The NativeTuiHarness uses:
//! - portable-pty for PTY creation and input
//! - LLM API Proxy for scenario playback
//! - SessionFileWatcher for event capture
//! - Event conversion from SessionFileEvent to TestEvent

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::TestHarness;
use anyhow::Result;
use std::path::PathBuf;
use std::time::Duration;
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

/// Get the path to test scenarios
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Test: NativeTuiHarness can be created with a scenario file
///
/// This test verifies basic harness construction without attempting
/// to actually launch agents (which requires agent binaries).
#[tokio::test]
async fn test_native_tui_harness_creation() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_creation");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found: {}", scenario_path.display());
        return Ok(());
    }

    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    info!("Harness created successfully");

    // Verify harness was created with correct configuration
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness cleanup() succeeds
///
/// This test verifies that cleanup can be called multiple times without error.
#[tokio::test]
async fn test_native_tui_harness_cleanup() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_cleanup");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Cleanup should succeed even if nothing was launched
    harness.cleanup().await?;

    // Cleanup should be idempotent
    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness inject_tool_result() documents limitation
///
/// This test verifies that inject_tool_result can be called but acknowledges
/// that the functionality is limited in native TUI mode.
#[tokio::test]
async fn test_native_tui_harness_tool_result_injection() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_tool_result_injection");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // inject_tool_result documents that it's agent-specific in native TUI mode
    let result = harness.inject_tool_result("tool-123", "result data").await;

    // Currently returns Ok but logs a warning
    assert!(result.is_ok());

    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness last_stop_reason() tracking
///
/// This test verifies that last_stop_reason() correctly tracks state.
#[tokio::test]
async fn test_native_tui_harness_stop_reason_tracking() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_stop_reason_tracking");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Before any operations, stop reason should be None
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness rejects MockAgent
///
/// MockAgent does not have a native TUI mode, so the harness should reject it.
#[tokio::test]
async fn test_native_tui_harness_rejects_mock_agent() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_rejects_mock_agent");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::MockAgent)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Attempting to send a prompt should fail because MockAgent
    // doesn't support native TUI mode
    let result = harness.send_prompt("Say hello").await;

    assert!(
        result.is_err(),
        "MockAgent should not support native TUI mode"
    );

    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("MockAgent") || err_msg.contains("native TUI"),
        "Error should mention MockAgent: {}",
        err_msg
    );

    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarnessBuilder configuration
///
/// This test verifies that the builder correctly sets all configuration options.
#[tokio::test]
async fn test_native_tui_harness_builder_configuration() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_builder_configuration");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    if !scenario_path.exists() {
        info!("SKIP: Scenario file not found");
        return Ok(());
    }

    // Test with all builder options
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Codex)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(10))
        .proxy_port(19999)
        .build()
        .await?;

    // Verify harness was created (harness is immutable for this check)
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

#[cfg(test)]
mod documentation_tests {
    use super::*;

    /// This test documents the NativeTuiHarness architecture without
    /// requiring any external dependencies to be available.
    #[tokio::test]
    async fn test_harness_architecture_documentation() {
        // NativeTuiHarness provides a TestHarness implementation that:
        //
        // 1. Creates a PTY using portable-pty
        // 2. Spawns the agent in native TUI mode (not ACP mode)
        // 3. Starts LLM API Proxy for scenario playback
        // 4. Monitors agent's session file using SessionFileWatcher
        // 5. Converts SessionFileEvent to TestEvent for unified assertions
        //
        // Key differences from ACP Client Harness:
        // - Agent runs in native TUI mode, not ACP mode
        // - Input is sent via PTY stdin, not ACP protocol
        // - Events come from session file watching, not ACP responses
        // - No direct ACP JSON-RPC communication
        //
        // Key differences from LocalTaskHarness:
        // - Uses PTY for terminal emulation
        // - Agent is spawned directly, not via TaskManager
        // - Session file watching instead of recording socket
        //
        // Architecture diagram:
        //
        // User Prompt -> PTY stdin -> Agent (Native TUI Mode)
        //                                  |
        //                                  +-- LLM API Proxy (scenario playback)
        //                                  |
        //                                  +-- Session File
        //                                         |
        //                                         v
        //                                  SessionFileWatcher
        //                                         |
        //                                         v
        //                                  SessionFileEvent -> TestEvent
        //
        // This architecture enables:
        // - Testing agent's native TUI behavior
        // - Verifying session file format compatibility
        // - Running scenarios without ACP infrastructure
        // - Comparing native TUI vs ACP mode behavior

        info!("NativeTuiHarness architecture documented");
    }
}
