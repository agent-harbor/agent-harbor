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
use crate::assertions_matrix::assert_stop_reason_for_agent;
use crate::client::TestAcpClient;
use crate::orchestrator::TestOrchestrator;
use crate::port_allocator::allocate_port;
use crate::{TestConfig, TestContext};
use agent_client_protocol as acp;
use agent_client_protocol::Agent;
use ah_scenario_format::{ResponseElement, Scenario, TimelineEvent};
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::info;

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
            {
                let ctx = context.lock().await;
                set_writable_session_mode_if_needed(
                    agent_type,
                    &connection,
                    &session_id,
                    &ctx.scenario,
                )
                .await
                .context("Failed to set writable session mode")?;
            }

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

            let ctx = context.lock().await;
            assert_prompt_response_matches_scenario(
                agent_type,
                &ctx.scenario,
                prompt_response.stop_reason,
            )?;
            assert_scenario_tool_execution(&ctx)?;
            assert_scenario_file_effects(&ctx).context("Scenario file-effect assertions failed")?;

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

#[derive(Debug, Clone)]
struct ExpectedToolUse {
    tool_name: String,
    tool_call_id: Option<String>,
    status: String,
    args: std::collections::HashMap<String, serde_yaml::Value>,
}

fn assert_prompt_response_matches_scenario(
    agent_type: AgentType,
    scenario: &Scenario,
    actual: acp::StopReason,
) -> Result<()> {
    let Some(expected) = expected_prompt_stop_reason(scenario) else {
        anyhow::ensure!(
            actual == acp::StopReason::EndTurn,
            "Prompt stop reason mismatch for {:?}: expected EndTurn by default, got {:?}",
            agent_type,
            actual
        );
        return Ok(());
    };

    assert_stop_reason_for_agent(actual, expected, agent_type)
}

fn expected_prompt_stop_reason(scenario: &Scenario) -> Option<acp::StopReason> {
    let idx = first_prompt_user_inputs_index(scenario)?;
    let TimelineEvent::UserInputs { user_inputs } = &scenario.timeline[idx].event else {
        return None;
    };
    user_inputs.iter().find_map(|input| {
        input
            .expected_response
            .as_ref()
            .and_then(|expected| expected.stop_reason.as_deref())
            .and_then(parse_stop_reason)
    })
}

fn parse_stop_reason(value: &str) -> Option<acp::StopReason> {
    match value
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .collect::<String>()
        .to_ascii_lowercase()
        .as_str()
    {
        "endturn" => Some(acp::StopReason::EndTurn),
        "maxtokens" => Some(acp::StopReason::MaxTokens),
        "maxturnrequests" => Some(acp::StopReason::MaxTurnRequests),
        "refusal" => Some(acp::StopReason::Refusal),
        "cancelled" | "canceled" => Some(acp::StopReason::Cancelled),
        _ => None,
    }
}

fn expected_tool_uses(scenario: &Scenario) -> Vec<ExpectedToolUse> {
    let mut tools = Vec::new();
    let start_idx = first_prompt_user_inputs_index(scenario).map(|idx| idx + 1).unwrap_or(0);

    for tagged in scenario.timeline.iter().skip(start_idx) {
        if matches!(&tagged.event, TimelineEvent::UserInputs { .. }) {
            break;
        }
        collect_expected_tool_uses_from_event(&tagged.event, &mut tools);
    }

    tools
}

fn first_prompt_user_inputs_index(scenario: &Scenario) -> Option<usize> {
    let mut first_any = None;
    let mut first_after_session_start = None;
    let mut after_session_start = false;

    for (idx, tagged) in scenario.timeline.iter().enumerate() {
        match &tagged.event {
            TimelineEvent::SessionStart { .. } => {
                after_session_start = true;
                first_after_session_start = None;
            }
            TimelineEvent::UserInputs { .. } => {
                if first_any.is_none() {
                    first_any = Some(idx);
                }
                if after_session_start && first_after_session_start.is_none() {
                    first_after_session_start = Some(idx);
                }
            }
            _ => {}
        }
    }

    first_after_session_start.or(first_any)
}

fn collect_expected_tool_uses_from_event(event: &TimelineEvent, tools: &mut Vec<ExpectedToolUse>) {
    match event {
        TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
            tools.push(ExpectedToolUse {
                tool_name: agent_tool_use.tool_name.clone(),
                tool_call_id: agent_tool_use.tool_call_id.clone(),
                status: agent_tool_use.status.clone().unwrap_or_else(|| "ok".to_string()),
                args: agent_tool_use.args.clone(),
            });
        }
        TimelineEvent::LlmResponse { llm_response, .. } => {
            for element in llm_response {
                if let ResponseElement::AgentToolUse { agent_tool_use } = element {
                    tools.push(ExpectedToolUse {
                        tool_name: agent_tool_use.tool_name.clone(),
                        tool_call_id: agent_tool_use.tool_call_id.clone(),
                        status: agent_tool_use.status.clone().unwrap_or_else(|| "ok".to_string()),
                        args: agent_tool_use.args.clone(),
                    });
                }
            }
        }
        _ => {}
    }
}

fn assert_scenario_tool_execution(ctx: &TestContext) -> Result<()> {
    let expected_tools = expected_tool_uses(&ctx.scenario);
    if expected_tools.is_empty() {
        return Ok(());
    }

    anyhow::ensure!(
        !ctx.tool_call_updates.is_empty(),
        "Scenario expected {} tool call(s), but the agent emitted no ACP tool call updates",
        expected_tools.len()
    );

    let expected_failure_ids: HashSet<&str> = expected_tools
        .iter()
        .filter(|tool| expected_status_is_failure(&tool.status))
        .filter_map(|tool| tool.tool_call_id.as_deref())
        .collect();

    for update in &ctx.tool_call_updates {
        if update.status == Some(agent_client_protocol_schema::ToolCallStatus::Failed)
            && !expected_failure_ids.contains(update.tool_call_id.as_str())
        {
            anyhow::bail!(
                "Agent reported failed or unsupported tool execution for tool_call_id={} title={:?}",
                update.tool_call_id,
                update.title
            );
        }
    }

    for expected in &expected_tools {
        let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
            continue;
        };
        let updates = ctx.tool_call_updates_for(tool_call_id);
        anyhow::ensure!(
            !updates.is_empty(),
            "Expected scenario tool `{}` with toolCallId `{}` was not executed by the agent",
            expected.tool_name,
            tool_call_id
        );

        let expected_terminal_status = if expected_status_is_failure(&expected.status) {
            agent_client_protocol_schema::ToolCallStatus::Failed
        } else {
            agent_client_protocol_schema::ToolCallStatus::Completed
        };

        anyhow::ensure!(
            updates.iter().any(|update| update.status == Some(expected_terminal_status)),
            "Expected scenario tool `{}` with toolCallId `{}` to reach {:?}; observed statuses: {:?}",
            expected.tool_name,
            tool_call_id,
            expected_terminal_status,
            updates.iter().map(|update| update.status).collect::<Vec<_>>()
        );
    }

    Ok(())
}

fn expected_status_is_failure(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "error" | "failed" | "failure"
    )
}

fn assert_scenario_file_effects(ctx: &TestContext) -> Result<()> {
    for expected in expected_tool_uses(&ctx.scenario) {
        if expected_status_is_failure(&expected.status) {
            continue;
        }

        match expected.tool_name.as_str() {
            "writeFile" | "write_file" => assert_write_file_effect(ctx, &expected)?,
            "editFile" | "edit_file" => assert_edit_file_effect(ctx, &expected)?,
            _ => {}
        }
    }

    Ok(())
}

fn assert_write_file_effect(ctx: &TestContext, expected: &ExpectedToolUse) -> Result<()> {
    let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
        return Ok(());
    };
    let Some(content) = first_string_arg(&expected.args, &["text", "content"]) else {
        return Ok(());
    };

    let full_path = ctx.config.working_directory.join(path);
    let actual = std::fs::read_to_string(&full_path)
        .with_context(|| format!("Expected writeFile to create {}", full_path.display()))?;
    anyhow::ensure!(
        actual == content,
        "writeFile content mismatch for {}: expected {:?}, got {:?}",
        full_path.display(),
        content,
        actual
    );
    Ok(())
}

fn assert_edit_file_effect(ctx: &TestContext, expected: &ExpectedToolUse) -> Result<()> {
    let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
        return Ok(());
    };
    let Some(old_string) = first_string_arg(&expected.args, &["old_string", "old_str"]) else {
        return Ok(());
    };
    let Some(new_string) = first_string_arg(&expected.args, &["new_string", "new_str"]) else {
        return Ok(());
    };

    let full_path = ctx.config.working_directory.join(path);
    let actual = std::fs::read_to_string(&full_path)
        .with_context(|| format!("Expected editFile to modify {}", full_path.display()))?;
    anyhow::ensure!(
        actual.contains(new_string),
        "editFile did not apply expected replacement in {}: missing new string {:?}; content was {:?}",
        full_path.display(),
        new_string,
        actual
    );
    anyhow::ensure!(
        old_string == new_string || !actual.contains(old_string),
        "editFile left the old string in {}: {:?}; content was {:?}",
        full_path.display(),
        old_string,
        actual
    );
    Ok(())
}

fn first_string_arg<'a>(
    args: &'a std::collections::HashMap<String, serde_yaml::Value>,
    keys: &[&str],
) -> Option<&'a str> {
    keys.iter().find_map(|key| args.get(*key)?.as_str())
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

async fn set_writable_session_mode_if_needed(
    agent_type: AgentType,
    connection: &impl acp::Agent,
    session_id: &acp::SessionId,
    scenario: &Scenario,
) -> Result<()> {
    if agent_type != AgentType::Codex || !scenario_requires_writable_workspace(scenario) {
        return Ok(());
    }

    info!("Setting writable session mode for Codex: auto");
    tokio::time::timeout(
        Duration::from_secs(30),
        connection.set_session_mode(acp::SetSessionModeRequest {
            session_id: session_id.clone(),
            mode_id: acp::SessionModeId(Arc::from("auto")),
            meta: None,
        }),
    )
    .await
    .context("session/set_mode timed out after 30s")?
    .context("session/set_mode failed for Codex")?;

    info!("Writable session mode set for Codex: auto");
    Ok(())
}

fn scenario_requires_writable_workspace(scenario: &Scenario) -> bool {
    expected_tool_uses(scenario).into_iter().any(|expected| {
        !expected_status_is_failure(expected.status.as_str())
            && matches!(
                expected.tool_name.as_str(),
                "writeFile" | "write_file" | "editFile" | "edit_file"
            )
    })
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

    #[test]
    fn test_scenario_tool_execution_requires_expected_tool_completion() {
        let scenario = edit_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("edit.yaml").with_working_directory(temp_dir.path());
        let ctx = TestContext::new(scenario, config);

        let err = assert_scenario_tool_execution(&ctx)
            .expect_err("missing expected tool completion should fail");
        write_test_log(
            "scenario_tool_execution_requires_expected_tool_completion",
            &format!("{err:#}"),
        );
        assert!(
            err.to_string().contains("no ACP tool call updates"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_scenario_tool_execution_rejects_failed_successful_tool() {
        let scenario = edit_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("edit.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update(
            "edit-hello-1",
            agent_client_protocol_schema::ToolCallStatus::Failed,
        ));

        let err = assert_scenario_tool_execution(&ctx)
            .expect_err("failed execution for expected successful tool should fail");
        write_test_log(
            "scenario_tool_execution_rejects_failed_successful_tool",
            &format!("{err:#}"),
        );
        assert!(
            err.to_string().contains("failed or unsupported tool execution"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_scenario_file_effects_require_edit_to_modify_file() {
        let scenario = edit_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let file_path = temp_dir.path().join("hello.py");
        std::fs::write(&file_path, "print(\"Hello, World!\")").expect("write fixture");
        let config = TestConfig::new("edit.yaml").with_working_directory(temp_dir.path());
        let ctx = TestContext::new(scenario, config);

        let err =
            assert_scenario_file_effects(&ctx).expect_err("missing edit side effect should fail");
        write_test_log(
            "scenario_file_effects_require_edit_to_modify_file",
            &format!("{err:#}"),
        );
        assert!(
            err.to_string().contains("missing new string"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_scenario_requires_writable_workspace_for_successful_file_edits() {
        let scenario = edit_scenario();
        write_test_log(
            "scenario_requires_writable_workspace_for_successful_file_edits",
            "edit_contract should require writable mode",
        );
        assert!(scenario_requires_writable_workspace(&scenario));

        let mut failing_edit = edit_scenario();
        if let TimelineEvent::AgentToolUse { agent_tool_use, .. } =
            &mut failing_edit.timeline[1].event
        {
            agent_tool_use.status = Some("error".to_string());
        }
        assert!(!scenario_requires_writable_workspace(&failing_edit));
    }

    #[test]
    fn test_expected_tool_uses_stop_at_next_user_turn() {
        let scenario: Scenario = serde_yaml::from_str(
            r#"
name: multi_turn_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "first"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: runCmd
      toolCallId: first-tool
      args:
        command: "pwd"
      status: ok
  - userInputs:
      - relativeTime: 1000
        input: "second"
  - agentToolUse:
      toolName: runCmd
      toolCallId: second-tool
      args:
        command: "ls"
      status: ok
"#,
        )
        .expect("parse scenario");

        let tools = expected_tool_uses(&scenario);
        write_test_log(
            "expected_tool_uses_stop_at_next_user_turn",
            &format!("{tools:?}"),
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool_call_id.as_deref(), Some("first-tool"));
        assert_eq!(
            expected_prompt_stop_reason(&scenario),
            Some(acp::StopReason::EndTurn)
        );
    }

    fn edit_scenario() -> Scenario {
        serde_yaml::from_str(
            r#"
name: edit_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "edit hello"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: editFile
      toolCallId: edit-hello-1
      args:
        file_path: "hello.py"
        old_string: "Hello, World!"
        new_string: "Hello, Agent!"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse edit scenario")
    }

    fn tool_update(
        id: &str,
        status: agent_client_protocol_schema::ToolCallStatus,
    ) -> crate::ToolCallUpdateRecord {
        crate::ToolCallUpdateRecord {
            session_id: "session".to_string(),
            tool_call_id: id.to_string(),
            status: Some(status),
            title: Some("editFile".to_string()),
            kind: None,
            has_content: false,
            has_locations: false,
            has_raw_input: false,
            has_raw_output: false,
            timestamp: std::time::Instant::now(),
        }
    }

    fn write_test_log(name: &str, content: &str) {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("test_template");
        std::fs::create_dir_all(&log_dir).expect("create test log dir");
        let log_path = log_dir.join(format!("{}-{}.log", name, uuid::Uuid::new_v4()));
        std::fs::write(log_path, content).expect("write test log");
    }
}
