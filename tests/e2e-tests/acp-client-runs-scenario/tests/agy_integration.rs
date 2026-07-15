// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for AntiGravity CLI Integration (M7)
//!
//! This module provides end-to-end tests verifying AntiGravity integration with Agent Harbor:
//!
//! 1. **e2e_agy_acp_handshake** - Verifies ACP initialize completes with `agy acp`
//! 2. **e2e_agy_simple_prompt_response** - Verifies basic prompt/response against LLM API Proxy
//! 3. **test_agent_capabilities_agy** - Unit test for AntiGravity AgentCapabilities
//!
//! # Test Strategy
//!
//! These tests:
//! - Start the LLM API Proxy in test-server mode serving scenario responses
//! - Launch the real `agy` binary via `agy acp` with synthetic config and settings
//! - Communicate with the agent via the ACP protocol over stdio
//!
//! Tests skip gracefully when the `agy` binary is unavailable.

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::port_allocator::allocate_port;
use acp_client_runs_scenario::{TestConfig, TestContext, client::TestAcpClient};
use agent_client_protocol::{self as acp, Agent};
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

/// Initialize tracing for tests with environment filter support.
fn init() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to scenario files.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("scenarios")
}

/// Returns true when the `agy` binary is on PATH and the launcher can resolve it.
fn agy_available() -> bool {
    let temp_dir = match TempDir::new() {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let launcher = AgentLauncher::new(temp_dir.path());
    launcher.is_agent_available(AgentType::AntiGravity)
}

/// Skip message printed when AntiGravity binary is unavailable.
fn agy_skip_message() -> &'static str {
    "agy binary not available; install via nix develop or ensure `agy` is on PATH"
}

// ============================================================================
// Unit test: test_agent_capabilities_agy
// ============================================================================

/// Verifies AntiGravity AgentCapabilities report the expected feature flags (M7).
#[test]
fn test_agent_capabilities_agy() {
    let caps = AgentType::AntiGravity.capabilities();

    assert!(
        !caps.supports_thinking,
        "AntiGravity should not advertise Anthropic-style thinking blocks"
    );
    assert!(
        !caps.requires_auth,
        "AntiGravity does not require auth (we use API key or skip it)"
    );
    assert!(
        !caps.supports_multimodal,
        "AntiGravity ACP initialize reports image=false"
    );
    assert_eq!(
        caps.preferred_api_style,
        acp_client_runs_scenario::config_gen::ApiStyle::OpenAi
    );
    assert_eq!(
        caps.preferred_api_style,
        AgentType::AntiGravity.preferred_api_style(),
        "capabilities API style should match preferred_api_style()"
    );

    assert_eq!(AgentType::AntiGravity.binary_names(), ["agy"]);
    assert_eq!(AgentType::AntiGravity.acp_args(), vec!["acp"]);
    assert_eq!(AgentType::AntiGravity.proxy_agent_type(), "antigravity");
    assert!(AgentType::AntiGravity.requires_proxy());
    assert!(!AgentType::AntiGravity.requires_scenario_arg());
    assert!(AgentType::AntiGravity.supports_native_tui());
}

// ============================================================================
// E2E: e2e_agy_acp_handshake
// ============================================================================

/// E2E test verifying ACP handshake completes with AntiGravity CLI (M7).
///
/// This test:
/// 1. Starts LLM API Proxy with a simple scenario
/// 2. Spawns `agy acp` with synthetic home
/// 3. Performs ACP initialize handshake
/// 4. Verifies handshake completes with protocol version match
#[tokio::test(flavor = "multi_thread")]
async fn e2e_agy_acp_handshake() -> Result<()> {
    init();
    tracing::info!("Test: e2e_agy_acp_handshake");

    if !agy_available() {
        tracing::warn!("{}", agy_skip_message());
        return Ok(());
    }

    let temp_dir = TempDir::new()?;

    let scenario_file = scenarios_dir().join("basic").join("simple_text_short.yaml");
    assert!(
        scenario_file.exists(),
        "Test scenario file not found: {}",
        scenario_file.display()
    );

    let port = allocate_port().await?;
    tracing::info!("Allocated port: {}", port);

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, port, AgentType::AntiGravity, None)
        .await?;
    tracing::info!(
        "Proxy spawned on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let agent = orchestrator.spawn_agent_by_type(AgentType::AntiGravity, port).await?;
    tracing::info!("AntiGravity agent spawned (PID: {})", agent.pid());

    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    let scenario = Scenario::from_file(&scenario_file)?;
    let test_config = TestConfig::new(&scenario_file)
        .with_working_directory(temp_dir.path())
        .with_timeout(30);
    let context = Arc::new(Mutex::new(TestContext::new(scenario, test_config)));
    let test_client = TestAcpClient::new(context.clone());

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

            tracing::info!("Sending ACP initialize request to AntiGravity...");
            let init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("AntiGravity ACP initialize failed")?;

            tracing::info!(
                "Initialize response: protocol_version={}",
                init_response.protocol_version
            );

            assert_eq!(
                init_response.protocol_version,
                acp::VERSION,
                "Protocol version should match"
            );

            tracing::info!("AntiGravity ACP handshake completed successfully");
            Ok::<(), anyhow::Error>(())
        })
        .await;

    orchestrator.cleanup().await?;
    test_result?;

    tracing::info!("e2e_agy_acp_handshake: Test completed successfully");
    Ok(())
}

// ============================================================================
// E2E: e2e_agy_simple_prompt_response
// ============================================================================

/// E2E test verifying basic prompt/response flow with AntiGravity against LLM API Proxy (M7).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_agy_simple_prompt_response() -> Result<()> {
    init();
    tracing::info!("Test: e2e_agy_simple_prompt_response");

    if !agy_available() {
        tracing::warn!("{}", agy_skip_message());
        return Ok(());
    }

    let temp_dir = TempDir::new()?;

    let scenario_file = scenarios_dir().join("basic").join("simple_text_short.yaml");
    assert!(
        scenario_file.exists(),
        "Test scenario file not found: {}",
        scenario_file.display()
    );

    let port = allocate_port().await?;
    tracing::info!("Allocated port: {}", port);

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    // AntiGravity traffic is OpenAI-format; proxy `--agent-type codex` is the
    // closest scenario profile until a dedicated AntiGravity tool profile lands.
    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, port, AgentType::Codex, None)
        .await?;
    tracing::info!(
        "Proxy spawned on port {} (codex agent-type for AntiGravity traffic)",
        proxy.port()
    );

    let agent = orchestrator.spawn_agent_by_type(AgentType::AntiGravity, port).await?;
    tracing::info!("AntiGravity agent spawned (PID: {})", agent.pid());

    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    let scenario = Scenario::from_file(&scenario_file)?;
    let test_config = TestConfig::new(&scenario_file)
        .with_working_directory(temp_dir.path())
        .with_timeout(180);
    let context = Arc::new(Mutex::new(TestContext::new(scenario, test_config)));
    let test_client = TestAcpClient::new(context.clone());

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

            let init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await?;
            tracing::info!(
                "Initialized AntiGravity: protocol_version={}",
                init_response.protocol_version
            );

            let session_response = connection
                .new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: None,
                })
                .await?;
            let session_id = session_response.session_id.clone();
            tracing::info!("AntiGravity session created: {}", session_id.0);

            tracing::info!("Sending prompt to AntiGravity...");
            let prompt_response = connection
                .prompt(acp::PromptRequest {
                    session_id: session_id.clone(),
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        text: "Reply with exactly: four".to_string(),
                        annotations: None,
                        meta: None,
                    })],
                    meta: None,
                })
                .await?;

            tracing::info!(
                "Prompt response: stop_reason={:?}",
                prompt_response.stop_reason
            );

            assert!(
                matches!(
                    prompt_response.stop_reason,
                    acp::StopReason::EndTurn | acp::StopReason::Cancelled
                ),
                "Expected EndTurn or Cancelled, got {:?}",
                prompt_response.stop_reason
            );

            Ok::<(), anyhow::Error>(())
        })
        .await;

    orchestrator.cleanup().await?;
    test_result?;

    tracing::info!("e2e_agy_simple_prompt_response: Test completed successfully");
    Ok(())
}
