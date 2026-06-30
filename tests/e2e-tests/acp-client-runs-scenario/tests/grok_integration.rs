// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for Grok Build CLI Integration (M7)
//!
//! This module provides end-to-end tests verifying Grok integration with Agent Harbor:
//!
//! 1. **e2e_grok_acp_handshake** - Verifies ACP initialize completes with `grok agent stdio`
//! 2. **e2e_grok_simple_prompt_response** - Verifies basic prompt/response against LLM API Proxy
//! 3. **test_agent_capabilities_grok** - Unit test for Grok AgentCapabilities
//!
//! # Test Strategy
//!
//! These tests:
//! - Start the LLM API Proxy in test-server mode serving scenario responses
//! - Launch the real `grok` binary via `grok agent stdio` with synthetic GROK_HOME
//! - Communicate with the agent via the ACP protocol over stdio
//!
//! Tests record explicit tracked skips when the `grok` binary or seeded credentials are unavailable.
//!
//! # References
//!
//! - Grok Build spec: specs/Public/3rd-Party-Agents/Grok-Build.md
//! - Agent launcher: tests/e2e-tests/acp-client-runs-scenario/src/agent_launcher.rs
//! - Orchestrator: tests/e2e-tests/acp-client-runs-scenario/src/orchestrator.rs

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::port_allocator::allocate_port;
use acp_client_runs_scenario::{TestConfig, TestContext, client::TestAcpClient};
use agent_client_protocol::{self as acp, Agent};
use ah_scenario_format::{ResponseElement, Scenario, TimelineEvent};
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

/// Returns true when the `grok` binary is on PATH and the launcher can resolve it.
fn grok_available() -> bool {
    let temp_dir = match TempDir::new() {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let launcher = AgentLauncher::new(temp_dir.path());
    launcher.is_agent_available(AgentType::Grok)
}

/// Returns true when OAuth credentials exist for non-interactive Grok launches.
fn grok_auth_available() -> bool {
    acp_client_runs_scenario::agent_launcher::grok_credentials_available()
}

/// Skip message printed when Grok binary is unavailable.
fn grok_skip_message() -> &'static str {
    "grok binary not available; install via nix develop or ensure `grok` is on PATH"
}

fn scenario_prompt(scenario: &Scenario) -> String {
    scenario
        .timeline
        .iter()
        .find_map(|tagged| {
            let TimelineEvent::UserInputs { user_inputs } = &tagged.event else {
                return None;
            };
            user_inputs.iter().find_map(|input| {
                ah_scenario_format::extract_prompt_from_input_content(&input.input)
                    .filter(|prompt| !prompt.trim().is_empty())
            })
        })
        .expect("scenario should contain a text user input")
}

fn expected_assistant_text(scenario: &Scenario) -> String {
    let mut expected = String::new();

    for tagged in &scenario.timeline {
        let TimelineEvent::LlmResponse { llm_response, .. } = &tagged.event else {
            continue;
        };

        for element in llm_response {
            let ResponseElement::Assistant { assistant } = element else {
                continue;
            };

            for chunk in assistant {
                if let Some(text) =
                    ah_scenario_format::extract_text_from_content_block(&chunk.content)
                {
                    expected.push_str(&text);
                }
            }
        }
    }

    expected
}

fn observed_assistant_text(ctx: &TestContext) -> String {
    ctx.agent_message_chunks.iter().map(|chunk| chunk.content.as_str()).collect()
}

// ============================================================================
// Unit test: test_agent_capabilities_grok
// ============================================================================

/// Verifies Grok AgentCapabilities report the expected feature flags (M7).
#[test]
fn test_agent_capabilities_grok() {
    let caps = AgentType::Grok.capabilities();

    assert!(
        !caps.supports_thinking,
        "Grok should not advertise Anthropic-style thinking blocks"
    );
    assert!(
        caps.requires_auth,
        "Grok requires auth for non-interactive ACP"
    );
    assert!(
        !caps.supports_multimodal,
        "Grok ACP initialize reports image=false in M1 PoC"
    );
    assert_eq!(
        caps.preferred_api_style,
        acp_client_runs_scenario::config_gen::ApiStyle::OpenAi
    );
    assert_eq!(
        caps.preferred_api_style,
        AgentType::Grok.preferred_api_style(),
        "capabilities API style should match preferred_api_style()"
    );

    assert_eq!(AgentType::Grok.binary_names(), ["grok"]);
    assert_eq!(AgentType::Grok.acp_args(), vec!["agent", "stdio"]);
    assert_eq!(AgentType::Grok.proxy_agent_type(), "grok");
    assert!(AgentType::Grok.requires_proxy());
    assert!(!AgentType::Grok.requires_scenario_arg());
    assert!(AgentType::Grok.supports_native_tui());
}

#[test]
fn test_grok_prompt_response_fixture_expectations_are_strong() -> Result<()> {
    let scenario_file = scenarios_dir().join("basic").join("simple_text_short.yaml");
    let scenario = Scenario::from_file(&scenario_file)?;

    assert_eq!(scenario_prompt(&scenario), "What is 2+2?");
    assert_eq!(expected_assistant_text(&scenario), "The answer is 4.");
    Ok(())
}

// ============================================================================
// E2E: e2e_grok_acp_handshake
// ============================================================================

/// E2E test verifying ACP handshake completes with Grok Build CLI (M7).
///
/// This test:
/// 1. Starts LLM API Proxy with a simple scenario
/// 2. Spawns `grok agent stdio` with synthetic GROK_HOME
/// 3. Performs ACP initialize handshake
/// 4. Verifies handshake completes with protocol version match
#[tokio::test(flavor = "multi_thread")]
async fn e2e_grok_acp_handshake() -> Result<()> {
    init();
    tracing::info!("Test: e2e_grok_acp_handshake");

    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );

    if !grok_available() {
        ci_skip_tracker::skip!(grok_skip_message());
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
        .spawn_proxy_for_agent(&scenario_file, port, AgentType::Grok, None)
        .await?;
    tracing::info!(
        "Proxy spawned on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let agent = orchestrator.spawn_agent_by_type(AgentType::Grok, port).await?;
    tracing::info!("Grok agent spawned (PID: {})", agent.pid());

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

            tracing::info!("Sending ACP initialize request to Grok...");
            let init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("Grok ACP initialize failed")?;

            tracing::info!(
                "Initialize response: protocol_version={}",
                init_response.protocol_version
            );

            assert_eq!(
                init_response.protocol_version,
                acp::VERSION,
                "Protocol version should match"
            );

            tracing::info!("Grok ACP handshake completed successfully");
            Ok::<(), anyhow::Error>(())
        })
        .await;

    orchestrator.cleanup().await?;
    test_result?;

    tracing::info!("e2e_grok_acp_handshake: Test completed successfully");
    Ok(())
}

// ============================================================================
// E2E: e2e_grok_simple_prompt_response
// ============================================================================

/// E2E test verifying basic prompt/response flow with Grok against LLM API Proxy (M7).
///
/// Requires seeded OAuth credentials (`~/.grok/auth.json` copy or `XAI_API_KEY`).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_grok_simple_prompt_response() -> Result<()> {
    init();
    tracing::info!("Test: e2e_grok_simple_prompt_response");

    ci_skip_tracker::skip_if_env_set!(
        "AH_TEST_GROK_INCOMPATIBLE",
        "Grok binary is incompatible with this host (runner pre-flight)"
    );

    if !grok_available() {
        ci_skip_tracker::skip!(grok_skip_message());
    }

    assert!(
        which::which("llm-api-proxy").is_ok(),
        "llm-api-proxy required; install via nix develop or comparable"
    );

    if !grok_auth_available() {
        ci_skip_tracker::skip!("Grok credentials not available (~/.grok/auth.json or XAI_API_KEY)");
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

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, port, AgentType::Grok, None)
        .await?;
    tracing::info!("Proxy spawned on port {} (grok agent-type)", proxy.port());

    let agent = orchestrator.spawn_agent_by_type(AgentType::Grok, port).await?;
    tracing::info!("Grok agent spawned (PID: {})", agent.pid());

    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    let scenario = Scenario::from_file(&scenario_file)?;
    let prompt_text = scenario_prompt(&scenario);
    let expected_response_text = expected_assistant_text(&scenario);
    assert!(
        !expected_response_text.trim().is_empty(),
        "Scenario must define non-empty assistant text for Grok prompt verification"
    );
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
                "Initialized Grok: protocol_version={}",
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
            tracing::info!("Grok session created: {}", session_id.0);

            tracing::info!("Sending prompt to Grok...");
            let prompt_response = connection
                .prompt(acp::PromptRequest {
                    session_id: session_id.clone(),
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        text: prompt_text.clone(),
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

            assert_eq!(
                prompt_response.stop_reason,
                acp::StopReason::EndTurn,
                "Expected EndTurn for completed Grok prompt, got {:?}",
                prompt_response.stop_reason
            );

            let observed_response_text = {
                let ctx = context.lock().await;
                observed_assistant_text(&ctx)
            };
            assert!(
                !observed_response_text.trim().is_empty(),
                "Grok prompt completed without emitting assistant text chunks"
            );
            assert_eq!(
                observed_response_text.trim(),
                expected_response_text.trim(),
                "Grok assistant text did not match LLM API Proxy scenario"
            );

            Ok::<(), anyhow::Error>(())
        })
        .await;

    orchestrator.cleanup().await?;
    test_result?;

    tracing::info!("e2e_grok_simple_prompt_response: Test completed successfully");
    Ok(())
}
