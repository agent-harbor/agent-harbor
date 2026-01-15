// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M27: Live E2E Tests for Codex Agent
//!
//! This module tests the Codex agent accessed via the codex-acp wrapper.
//! Codex uses environment variables for configuration and the OpenAI Responses API.
//!
//! # Configuration
//!
//! Codex requires explicit authentication before creating sessions:
//! - Set `CODEX_API_KEY` environment variable (read by `load_auth()` in codex-core)
//! - Set `OPENAI_BASE_URL` to override the API endpoint
//! - Call `authenticate` with method_id="codex-api-key" before `new_session`
//!
//! # OpenAI Responses API
//!
//! Codex uses the OpenAI Responses API (`/v1/responses`) which has a different
//! streaming format than the Chat Completions API:
//! - SSE events include: `response.created`, `response.output_text.delta`,
//!   `response.output_item.done`, `response.completed`
//! - Request uses `input` instead of `messages` for conversation history
//! - See: <https://platform.openai.com/docs/api-reference/responses-streaming>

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

/// Check if Codex binary is available
fn check_codex_available() -> bool {
    let temp_dir = TempDir::new().unwrap();
    let launcher = AgentLauncher::new(temp_dir.path());
    launcher.is_agent_available(AgentType::Codex)
}

/// Note: Codex tests require OAuth authentication with OpenAI.
/// These tests will be skipped if:
/// 1. codex-acp binary is not available
/// 2. Authentication fails (user not logged in to Codex)
///
/// To run these tests, first authenticate with `codex login`.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_codex_simple_text() -> Result<()> {
    init_logging();
    info!("Test: e2e_codex_simple_text");

    // Skip if Codex is not available
    if !check_codex_available() {
        info!("Skipping test - codex-acp binary not available in PATH");
        return Ok(());
    }

    // Note: This test requires Codex OAuth authentication.
    // If you see "Authentication required" errors, run `codex login` first.
    // For CI environments, consider using CODEX_API_KEY if supported.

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

    // Spawn proxy configured for Codex agent type
    info!("Spawning LLM API Proxy...");
    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, port, AgentType::Codex, None)
        .await
        .context("Failed to spawn proxy")?;
    info!("Proxy spawned on port {}", proxy.port());

    // Spawn Codex agent
    info!("Spawning Codex agent...");
    let agent = orchestrator
        .spawn_agent_by_type(AgentType::Codex, port)
        .await
        .context("Failed to spawn Codex agent")?;
    info!("Codex agent spawned with PID: {}", agent.pid());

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

            // Authenticate using API key method
            // Codex requires explicit authentication before creating sessions.
            // The method_id "codex-api-key" tells Codex to read the CODEX_API_KEY
            // environment variable and save it to auth.json.
            info!("Authenticating with codex-api-key method...");
            connection
                .authenticate(acp::AuthenticateRequest {
                    method_id: "codex-api-key".into(),
                    meta: None,
                })
                .await
                .context("Authentication failed")?;
            info!("Authentication successful");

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
            // Note: Codex behavior is assumed spec-compliant, but we use the behavior trait
            let behavior =
                acp_client_runs_scenario::agent_types::get_agent_behavior(AgentType::Codex);
            let expected_stop = behavior.expected_cancellation_stop_reason();
            info!("Expected stop reason for Codex: {:?}", expected_stop);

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

/// Note: Codex tests require OAuth authentication with OpenAI.
/// See e2e_codex_simple_text for details.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_codex_tool_call() -> Result<()> {
    init_logging();
    info!("Test: e2e_codex_tool_call");

    // Skip if Codex is not available
    if !check_codex_available() {
        info!("Skipping test - codex-acp binary not available in PATH");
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

    // Spawn proxy configured for Codex agent type
    let _proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, port, AgentType::Codex, None)
        .await
        .context("Failed to spawn proxy")?;

    // Spawn Codex agent
    let agent = orchestrator
        .spawn_agent_by_type(AgentType::Codex, port)
        .await
        .context("Failed to spawn Codex agent")?;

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

            // Initialize and authenticate
            let _init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await?;

            // Authenticate using API key method
            connection
                .authenticate(acp::AuthenticateRequest {
                    method_id: "codex-api-key".into(),
                    meta: None,
                })
                .await
                .context("Authentication failed")?;

            // Create session
            let session_response = connection
                .new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: None,
                })
                .await
                .context("Session new failed")?;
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
                .await
                .context("Session prompt failed")?;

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
