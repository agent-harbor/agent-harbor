// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for the MiniMax Code ACP integration (MiniMax Code campaign M7).
//!
//! 1. **test_agent_capabilities_minimax_code** - the test agent type's
//!    capabilities and launch metadata.
//! 2. **e2e_minimax_code_acp_handshake_and_prompt** - `mcode acp`, launched
//!    through the production adapter in a synthetic data dir routed to the LLM
//!    API Proxy, completes `initialize`, `session/new` and one prompt, and
//!    streams the scenario's assistant text back.
//!
//! The binary is the one on PATH (the dev profile's Nix package); a host
//! without it records a tracked skip. MiniMax Code 0.7.6 aborts in
//! better-sqlite3 teardown in about a third of runs
//! (`issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org`);
//! that abort happens at exit, after the prompt this test checks.
//!
//! # References
//!
//! - specs/3rd-Party-Agents/MiniMax-Code.md (§ ACP, § Measured behaviour)
//! - tests/e2e-tests/acp-client-runs-scenario/src/agent_launcher.rs
//!   (`spawn_minimax_code_agent`)

use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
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

/// Returns true when `mcode` is on PATH and the launcher can resolve it.
fn mcode_available() -> bool {
    let temp_dir = match TempDir::new() {
        Ok(dir) => dir,
        Err(_) => return false,
    };
    let launcher = AgentLauncher::new(temp_dir.path());
    launcher.is_agent_available(AgentType::MinimaxCode)
}

/// Skip message recorded when the MiniMax Code binary is unavailable.
fn mcode_skip_message() -> &'static str {
    "mcode (MiniMax Code) not available; install @minimax-ai/code or put `mcode` on PATH \
     (packaged in milestones/2026-11-23-MiniMax-Code-Integration.milestones.org M15)"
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

/// The test agent type carries MiniMax Code's ACP launch metadata.
#[test]
fn test_agent_capabilities_minimax_code() {
    let agent = AgentType::MinimaxCode;
    let caps = agent.capabilities();
    assert!(
        !caps.requires_auth,
        "the custom provider needs no MiniMax account"
    );
    assert_eq!(
        caps.preferred_api_style,
        acp_client_runs_scenario::config_gen::ApiStyle::Anthropic
    );
    assert_eq!(agent.binary_names(), ["mcode"]);
    assert_eq!(agent.acp_args(), vec!["acp"]);
    assert_eq!(agent.proxy_agent_type(), "minimax-code");
    assert!(agent.supports_acp());
    assert!(
        !agent.supports_native_tui(),
        "the native TUI path is M9/M12"
    );
    assert_eq!(
        AgentType::from(ah_domain_types::AgentSoftware::MinimaxCode),
        agent
    );
    assert_eq!(
        ah_domain_types::AgentSoftware::try_from(agent).unwrap(),
        ah_domain_types::AgentSoftware::MinimaxCode
    );
}

/// `mcode acp` completes the handshake and one prompt against the LLM API
/// Proxy, and the assistant text it streams is the scenario's.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_minimax_code_acp_handshake_and_prompt() -> Result<()> {
    init();
    if !mcode_available() {
        ci_skip_tracker::skip!(mcode_skip_message());
    }

    let temp_dir = TempDir::new()?;
    let scenario_file = scenarios_dir().join("basic").join("simple_text_short.yaml");
    assert!(
        scenario_file.exists(),
        "Test scenario file not found: {}",
        scenario_file.display()
    );

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, 0, AgentType::MinimaxCode, None)
        .await?;
    let port = proxy.port();
    let agent = orchestrator.spawn_agent_by_type(AgentType::MinimaxCode, port).await?;
    tracing::info!("MiniMax Code spawned (PID: {})", agent.pid());

    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    let scenario = Scenario::from_file(&scenario_file)?;
    let prompt_text = scenario_prompt(&scenario);
    let expected_response_text = expected_assistant_text(&scenario);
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
                .await
                .context("MiniMax Code ACP initialize failed")?;
            assert_eq!(
                init_response.protocol_version,
                acp::VERSION,
                "Protocol version should match"
            );
            assert!(
                init_response.agent_capabilities.load_session,
                "mcode acp advertises loadSession (spec § ACP)"
            );

            let session_response = connection
                .new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: AgentType::MinimaxCode.acp_new_session_meta(),
                })
                .await
                .context("MiniMax Code session/new failed")?;
            let session_id = session_response.session_id.clone();
            assert!(
                session_id.0.starts_with("mvs_"),
                "MiniMax Code session ids are mvs_<hex>: {}",
                session_id.0
            );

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
                .await
                .context("MiniMax Code prompt failed")?;
            assert_eq!(
                prompt_response.stop_reason,
                acp::StopReason::EndTurn,
                "Expected EndTurn, got {:?}",
                prompt_response.stop_reason
            );

            let observed_response_text = {
                let ctx = context.lock().await;
                observed_assistant_text(&ctx)
            };
            assert_eq!(
                observed_response_text.trim(),
                expected_response_text.trim(),
                "MiniMax Code assistant text did not match the scenario"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await;

    orchestrator.cleanup().await?;
    test_result
}
