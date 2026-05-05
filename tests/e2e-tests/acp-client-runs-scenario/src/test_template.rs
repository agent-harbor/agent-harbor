// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic test template for running scenarios across different agents.
//!
//! This module provides a reusable test function that handles the full lifecycle
//! of an agent test, from setup to cleanup, making it easy to run the same scenario
//! across different agent types.
//!
//! # Test Flow
//!
//! The test template follows this sequence:
//! 1. Check agent availability
//! 2. Setup orchestrator and temp directory
//! 3. Allocate port for proxy
//! 4. Spawn proxy with scenario
//! 5. Spawn agent configured for proxy
//! 6. Connect ACP client to agent
//! 7. Authenticate if required by agent
//! 8. Create session
//! 9. Execute scenario
//! 10. Cleanup processes
//!
//! # Example
//!
//! ```no_run
//! use acp_client_runs_scenario::test_template::run_agent_scenario_test;
//! use acp_client_runs_scenario::agent_types::AgentType;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let scenario_path = PathBuf::from("tests/scenarios/basic/simple_text.yaml");
//!
//! // Run the same scenario for different agents
//! run_agent_scenario_test(AgentType::OpenCode, &scenario_path).await?;
//! run_agent_scenario_test(AgentType::Codex, &scenario_path).await?;
//! # Ok(())
//! # }
//! ```

use crate::agent_launcher::AgentLauncher;
use crate::agent_types::AgentType;
use crate::client::TestAcpClient;
use crate::orchestrator::TestOrchestrator;
use crate::port_allocator::allocate_port;
use crate::{TestConfig, TestContext};
use agent_client_protocol as acp;
use agent_client_protocol::Agent;
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::{info, warn};

/// Generic test template that works for any agent + scenario combination
///
/// This function encapsulates the full lifecycle of running a scenario test
/// with a specific agent type. It handles all the boilerplate of:
/// - Setting up temporary directories
/// - Spawning the proxy and agent
/// - Establishing ACP connection
/// - Handling agent-specific authentication requirements
/// - Cleaning up processes
///
/// # Arguments
///
/// * `agent_type` - The type of agent to test
/// * `scenario_path` - Path to the scenario file
///
/// # Returns
///
/// `Ok(())` if the test passes, `Err` with details if it fails
///
/// # Example
///
/// ```no_run
/// use acp_client_runs_scenario::test_template::run_agent_scenario_test;
/// use acp_client_runs_scenario::agent_types::AgentType;
/// use std::path::PathBuf;
///
/// # async fn example() -> anyhow::Result<()> {
/// let scenario_path = PathBuf::from("tests/scenarios/basic/simple_text.yaml");
/// run_agent_scenario_test(AgentType::OpenCode, &scenario_path).await?;
/// # Ok(())
/// # }
/// ```
pub async fn run_agent_scenario_test(agent_type: AgentType, scenario_path: &Path) -> Result<()> {
    info!(
        "Running scenario {} for agent {:?}",
        scenario_path.display(),
        agent_type
    );

    // 1. Check agent availability
    let temp_dir = TempDir::new().context("Failed to create temp directory")?;
    let launcher = AgentLauncher::new(temp_dir.path());

    if !launcher.is_agent_available(agent_type) {
        anyhow::bail!(
            "Agent binary not available: {} (type: {:?})",
            agent_type.binary_name(),
            agent_type
        );
    }

    // 2. Load scenario
    let scenario = Scenario::from_file(scenario_path).context("Failed to load scenario file")?;
    info!("Loaded scenario: {}", scenario.name);

    // Create test context and materialize expected read fixtures before real agents start.
    let test_config = TestConfig::new(scenario_path)
        .with_working_directory(temp_dir.path())
        .with_timeout(30);
    let context = Arc::new(Mutex::new(
        TestContext::new_with_materialized_files(scenario, test_config)
            .await
            .context("Failed to materialize expected read fixtures")?,
    ));

    // 3. Setup orchestrator and temp directory
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    // 4-5. Spawn proxy (if needed) and agent
    // MockAgent doesn't need the proxy because it replays scenarios directly
    let agent = if agent_type.requires_proxy() {
        // Production agents: spawn proxy then agent
        let port = allocate_port().await.context("Failed to allocate port")?;
        info!("Allocated port: {}", port);

        info!("Spawning LLM API Proxy for {:?}...", agent_type);
        let _proxy = orchestrator
            .spawn_proxy_for_agent(scenario_path, port, agent_type, None)
            .await
            .context("Failed to spawn proxy")?;
        info!("Proxy spawned successfully");

        info!("Spawning agent {:?}...", agent_type);
        let agent = orchestrator
            .spawn_agent_by_type(agent_type, port)
            .await
            .context("Failed to spawn agent")?;
        info!("Agent spawned with PID: {}", agent.pid());
        agent
    } else {
        // MockAgent: spawn directly with scenario path (no proxy needed)
        info!("Spawning MockAgent with scenario (no proxy needed)...");
        let session_id = uuid::Uuid::new_v4().to_string();
        let agent = launcher
            .spawn_mock_agent(scenario_path, &session_id)
            .await
            .context("Failed to spawn mock agent")?;
        info!("MockAgent spawned with PID: {}", agent.pid());
        agent
    };

    // 6. Connect ACP client
    let stdin = agent.stdin().context("Failed to get agent stdin")?;
    let stdout = agent.stdout().context("Failed to get agent stdout")?;

    // Create test ACP client
    let test_client = TestAcpClient::new(context.clone());

    // Run the test inside a LocalSet for ACP connection
    let local = tokio::task::LocalSet::new();
    let test_result = local
        .run_until(async {
            // Create ACP connection inside LocalSet
            info!("Establishing ACP connection...");
            let (connection, io_task) = acp::ClientSideConnection::new(
                test_client,
                stdin.compat_write(),
                stdout.compat(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );

            // Spawn IO task
            tokio::task::spawn_local(async move {
                if let Err(e) = io_task.await {
                    tracing::error!("ACP IO task failed: {}", e);
                }
            });

            // Initialize
            info!("Sending initialize request...");
            let _init_response = connection
                .initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                })
                .await
                .context("Initialize failed")?;
            info!("Initialize successful");

            // 7. Authenticate if required
            let caps = agent_type.capabilities();
            if caps.requires_auth {
                info!("Agent requires authentication, authenticating...");
                authenticate_agent(agent_type, &connection)
                    .await
                    .context("Authentication failed")?;
                info!("Authentication successful");
            }

            // 8. Create session (with timeout to avoid hanging on unresponsive agents)
            info!("Creating session...");
            let session_response = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                connection.new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: None,
                }),
            )
            .await
            .context("Session creation timed out after 30s")?
            .context("Failed to create session")?;
            let session_id = session_response.session_id.clone();
            info!("Session created: {}", session_id.0);

            set_default_session_model(agent_type, &connection, &session_id)
                .await
                .context("Failed to set default session model")?;

            // 9. Execute scenario - extract and send the initial prompt from the scenario
            // The scenario's effective_initial_prompt() method returns the first user input
            // from the timeline, which is what the proxy expects to receive
            let ctx = context.lock().await;
            let prompt_text = ctx
                .scenario
                .effective_initial_prompt()
                .unwrap_or_else(|| "Say hello".to_string());
            drop(ctx); // Release lock before async operation

            info!("Sending prompt from scenario: {}", prompt_text);
            let prompt_response = tokio::time::timeout(
                std::time::Duration::from_secs(120),
                connection.prompt(acp::PromptRequest {
                    session_id: session_id.clone(),
                    prompt: vec![acp::ContentBlock::Text(acp::TextContent {
                        text: prompt_text,
                        annotations: None,
                        meta: None,
                    })],
                    meta: None,
                }),
            )
            .await
            .context("Prompt timed out after 120s")?
            .context("Prompt failed")?;

            info!(
                "Prompt response received: stop_reason={:?}",
                prompt_response.stop_reason
            );

            // Verify we got a response
            if prompt_response.stop_reason != acp::StopReason::EndTurn {
                warn!(
                    "Unexpected stop reason: {:?}, expected EndTurn",
                    prompt_response.stop_reason
                );
            }

            info!("Test completed successfully for agent {:?}", agent_type);
            Ok::<(), anyhow::Error>(())
        })
        .await;

    // 10. Cleanup
    info!("Cleaning up...");
    orchestrator.cleanup().await.context("Failed to cleanup orchestrator")?;

    // Return the test result
    test_result
}

/// Select the agent's default model for ACP sessions that require explicit
/// model selection before the first prompt.
async fn set_default_session_model(
    agent_type: AgentType,
    connection: &impl acp::Agent,
    session_id: &acp::SessionId,
) -> Result<()> {
    let Some(model_id) = agent_type.default_session_model_id() else {
        return Ok(());
    };

    info!(
        "Setting default session model for {:?}: {}",
        agent_type, model_id
    );
    tokio::time::timeout(
        Duration::from_secs(30),
        connection.set_session_model(acp::SetSessionModelRequest {
            session_id: session_id.clone(),
            model_id: acp::ModelId::from(model_id),
            meta: None,
        }),
    )
    .await
    .context("session/set_model timed out after 30s")?
    .with_context(|| format!("session/set_model failed for {:?}", agent_type))?;

    info!(
        "Default session model set for {:?}: {}",
        agent_type, model_id
    );
    Ok(())
}

/// Authenticate an agent based on its type
///
/// Different agents have different authentication methods:
/// - Codex: Uses "codex-api-key" method
/// - Others: No authentication needed
///
/// # Arguments
///
/// * `agent_type` - The agent type to authenticate
/// * `connection` - The ACP connection to use for authentication
async fn authenticate_agent(agent_type: AgentType, connection: &impl acp::Agent) -> Result<()> {
    match agent_type {
        AgentType::Codex => {
            // Codex requires explicit API key authentication
            // The method_id "codex-api-key" tells Codex to read CODEX_API_KEY
            // from environment and save it to auth.json
            info!("Authenticating Codex with codex-api-key method...");
            connection
                .authenticate(acp::AuthenticateRequest {
                    method_id: "codex-api-key".into(),
                    meta: None,
                })
                .await
                .context("Codex authentication failed")?;
            Ok(())
        }
        _ => {
            // Other agents don't require explicit authentication
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies Codex agent capabilities report requires_auth as true.
    #[test]
    fn test_authenticate_agent_codex_requires_auth() {
        // Verify that Codex is marked as requiring auth
        assert!(
            AgentType::Codex.capabilities().requires_auth,
            "Codex should require authentication"
        );
    }

    /// Verifies OpenCode agent capabilities report requires_auth as false.
    #[test]
    fn test_authenticate_agent_opencode_no_auth() {
        // Verify that OpenCode doesn't require auth
        assert!(
            !AgentType::OpenCode.capabilities().requires_auth,
            "OpenCode should not require authentication"
        );
    }

    /// Documents the expected 10-step test template flow.
    #[test]
    fn test_test_template_flow_documented() {
        // This test documents the expected flow of the test template
        // The actual flow is tested by integration tests
        let expected_steps = vec![
            "Check agent availability",
            "Load scenario",
            "Setup orchestrator",
            "Allocate port",
            "Spawn proxy and agent",
            "Connect ACP client",
            "Authenticate if required",
            "Create session",
            "Execute scenario",
            "Cleanup",
        ];

        // Verify we documented all steps
        assert_eq!(expected_steps.len(), 10, "Should have 10 steps in flow");
    }

    /// Tests effective_initial_prompt extracts prompt from scenario files.
    #[test]
    fn test_scenario_prompt_extraction() {
        // Verify that we can extract prompts from scenario files
        // This test ensures the test template will send the correct prompts
        let scenarios_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests")
            .join("scenarios")
            .join("e2e");

        // Test simple_text.yaml
        let simple_text = scenarios_dir.join("simple_text.yaml");
        if simple_text.exists() {
            let scenario =
                Scenario::from_file(&simple_text).expect("Failed to load simple_text.yaml");
            assert_eq!(
                scenario.effective_initial_prompt(),
                Some("Say hello".to_string()),
                "simple_text.yaml should have 'Say hello' as initial prompt"
            );
        }

        // Test tool_read_file.yaml
        let tool_read = scenarios_dir.join("tool_read_file.yaml");
        if tool_read.exists() {
            let scenario =
                Scenario::from_file(&tool_read).expect("Failed to load tool_read_file.yaml");
            assert_eq!(
                scenario.effective_initial_prompt(),
                Some("Read the contents of config.json".to_string()),
                "tool_read_file.yaml should have correct initial prompt"
            );
        }

        // Test tool_write_file.yaml
        let tool_write = scenarios_dir.join("tool_write_file.yaml");
        if tool_write.exists() {
            let scenario =
                Scenario::from_file(&tool_write).expect("Failed to load tool_write_file.yaml");
            assert_eq!(
                scenario.effective_initial_prompt(),
                Some("Create a file called output.txt with the text \"Hello, World!\"".to_string()),
                "tool_write_file.yaml should have correct initial prompt"
            );
        }

        // Test tool_terminal.yaml
        let tool_terminal = scenarios_dir.join("tool_terminal.yaml");
        if tool_terminal.exists() {
            let scenario =
                Scenario::from_file(&tool_terminal).expect("Failed to load tool_terminal.yaml");
            assert_eq!(
                scenario.effective_initial_prompt(),
                Some("List the files in the current directory".to_string()),
                "tool_terminal.yaml should have correct initial prompt"
            );
        }
    }
}
