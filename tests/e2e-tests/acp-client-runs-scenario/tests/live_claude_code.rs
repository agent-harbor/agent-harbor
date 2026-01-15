// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M27: Live E2E Tests for Claude Code Agent
//!
//! This module tests the Claude Code agent accessed via the claude-code-acp wrapper.
//! Claude Code uses environment variables for configuration and prefers Anthropic native API style.

use acp_client_runs_scenario::{
    TestContext, agent_launcher::AgentLauncher, agent_types::AgentType, client::TestAcpClient,
    orchestrator::TestOrchestrator, port_allocator::allocate_port,
};
use agent_client_protocol::{self as acp, Agent};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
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

/// Get the path to the test scenarios directory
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

/// Check if Claude Code binary is available
fn check_claude_code_available() -> bool {
    let temp_dir = TempDir::new().unwrap();
    let launcher = AgentLauncher::new(temp_dir.path());
    launcher.is_agent_available(AgentType::ClaudeCode)
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_claude_code_simple_text() -> Result<()> {
    init_logging();
    info!("Test: e2e_claude_code_simple_text");

    // Skip if Claude Code is not available
    if !check_claude_code_available() {
        info!("Skipping test - claude-code-acp binary not available in PATH");
        return Ok(());
    }

    // Create temporary working directory
    let temp_dir = TempDir::new().context("Failed to create temp dir")?;
    info!("Test working directory: {}", temp_dir.path().display());

    // Get scenario file
    let scenario_file = scenarios_dir().join("e2e").join("simple_text.yaml");
    assert!(
        scenario_file.exists(),
        "Scenario file not found: {}",
        scenario_file.display()
    );

    // Load scenario
    let scenario = Scenario::from_file(&scenario_file).context("Failed to load scenario")?;
    info!("Scenario loaded: {}", scenario.name);

    // Create orchestrator
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    // Allocate port dynamically
    let port = allocate_port().await.context("Failed to allocate port")?;
    info!("Allocated port: {}", port);

    // Spawn proxy
    info!("Spawning LLM API Proxy...");
    let proxy = orchestrator
        .spawn_proxy(&scenario_file, port)
        .await
        .context("Failed to spawn proxy")?;
    info!("Proxy spawned on port {}", proxy.port());

    // Spawn Claude Code agent
    info!("Spawning Claude Code agent...");
    let agent = orchestrator
        .spawn_agent_by_type(AgentType::ClaudeCode, port)
        .await
        .context("Failed to spawn Claude Code agent")?;
    info!("Claude Code agent spawned with PID: {}", agent.pid());

    // Get stdin/stdout from agent
    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    // Create test context
    let test_config = acp_client_runs_scenario::TestConfig::new(&scenario_file)
        .with_working_directory(temp_dir.path())
        .with_timeout(30);
    let context = Arc::new(Mutex::new(TestContext::new(scenario, test_config)));

    // Create test ACP client
    let test_client = TestAcpClient::new(context.clone());

    // Create LocalSet first, then create connection inside it
    let local = tokio::task::LocalSet::new();
    let test_result = local
        .run_until(async {
            // Create ACP connection INSIDE the LocalSet
            info!("Establishing ACP connection...");
            let (connection, io_task) = acp::ClientSideConnection::new(
                test_client,
                stdin.compat_write(),
                stdout.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );

            // Spawn IO task in LocalSet
            tokio::task::spawn_local(async move {
                if let Err(e) = io_task.await {
                    tracing::error!("ACP IO task failed: {}", e);
                }
            });

            // Initialize
            info!("Sending initialize request...");
            let init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("Initialize failed")?;
            info!(
                "Initialize response received: protocol_version={}",
                init_response.protocol_version
            );

            // Create session
            info!("Creating new session...");
            let session_response = connection
                .new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: None,
                })
                .await
                .context("Session new failed")?;
            let session_id = session_response.session_id.clone();
            info!("Session created: {}", session_id.0);

            // Send prompt
            info!("Sending prompt...");
            let prompt_text = "Say hello";
            let prompt_response = connection
                .prompt(acp::PromptRequest {
                    session_id: session_id.clone(),
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        text: prompt_text.to_string(),
                        annotations: None,
                        meta: None,
                    })],
                    meta: None,
                })
                .await
                .context("Session prompt failed")?;

            info!(
                "Prompt response received: stop_reason={:?}",
                prompt_response.stop_reason
            );

            // Verify stop reason
            // Note: Claude Code behavior is assumed spec-compliant, but we use the behavior trait
            let behavior =
                acp_client_runs_scenario::agent_types::get_agent_behavior(AgentType::ClaudeCode);
            let expected_stop = behavior.expected_cancellation_stop_reason();
            info!("Expected stop reason for Claude Code: {:?}", expected_stop);

            // For a normal prompt, we expect EndTurn
            assert_eq!(
                prompt_response.stop_reason,
                acp::StopReason::EndTurn,
                "Expected StopReason::EndTurn for normal completion"
            );

            info!("Test completed successfully!");
            Ok::<(), anyhow::Error>(())
        })
        .await;

    // Cleanup
    info!("Cleaning up...");
    orchestrator.cleanup().await.context("Cleanup failed")?;

    test_result?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_claude_code_tool_call() -> Result<()> {
    init_logging();
    info!("Test: e2e_claude_code_tool_call");

    // Skip if Claude Code is not available
    if !check_claude_code_available() {
        info!("Skipping test - claude-code-acp binary not available in PATH");
        return Ok(());
    }

    // Create temporary working directory
    let temp_dir = TempDir::new().context("Failed to create temp dir")?;

    // Get scenario file for tool calls
    let scenario_file = scenarios_dir().join("e2e").join("tool_call.yaml");
    if !scenario_file.exists() {
        info!(
            "Skipping test - scenario file not found: {}",
            scenario_file.display()
        );
        return Ok(());
    }

    // Load scenario
    let scenario = Scenario::from_file(&scenario_file).context("Failed to load scenario")?;
    info!("Scenario loaded: {}", scenario.name);

    // Create orchestrator
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    // Allocate port dynamically
    let port = allocate_port().await.context("Failed to allocate port")?;
    info!("Allocated port: {}", port);

    // Spawn proxy
    let _proxy = orchestrator
        .spawn_proxy(&scenario_file, port)
        .await
        .context("Failed to spawn proxy")?;

    // Spawn Claude Code agent
    let agent = orchestrator
        .spawn_agent_by_type(AgentType::ClaudeCode, port)
        .await
        .context("Failed to spawn Claude Code agent")?;

    // Get stdin/stdout from agent
    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    // Create test context
    let test_config = acp_client_runs_scenario::TestConfig::new(&scenario_file)
        .with_working_directory(temp_dir.path())
        .with_timeout(30);
    let context = Arc::new(Mutex::new(TestContext::new(scenario, test_config)));

    // Create test ACP client
    let test_client = TestAcpClient::new(context.clone());

    // Create LocalSet and run test
    let local = tokio::task::LocalSet::new();
    let test_result = local
        .run_until(async {
            let (connection, io_task) = acp::ClientSideConnection::new(
                test_client,
                stdin.compat_write(),
                stdout.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );

            tokio::task::spawn_local(async move {
                if let Err(e) = io_task.await {
                    tracing::error!("ACP IO task failed: {}", e);
                }
            });

            // Initialize and create session
            let _init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await?;

            let session_response = connection
                .new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: None,
                })
                .await?;
            let session_id = session_response.session_id.clone();

            // Send prompt that triggers tool call
            let prompt_response = connection
                .prompt(acp::PromptRequest {
                    session_id: session_id.clone(),
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        text: "Read the file test.txt".to_string(),
                        annotations: None,
                        meta: None,
                    })],
                    meta: None,
                })
                .await?;

            info!(
                "Tool call prompt response: stop_reason={:?}",
                prompt_response.stop_reason
            );

            // Verify the prompt completed
            // Note: Tool calls typically result in EndTurn stop reason
            assert_eq!(
                prompt_response.stop_reason,
                acp::StopReason::EndTurn,
                "Expected StopReason::EndTurn for completion"
            );

            info!("Tool call test completed successfully!");
            Ok::<(), anyhow::Error>(())
        })
        .await;

    // Cleanup
    orchestrator.cleanup().await.context("Cleanup failed")?;

    test_result?;
    Ok(())
}
