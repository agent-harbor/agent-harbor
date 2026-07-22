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
use crate::{TestConfig, TestContext};
use agent_client_protocol as acp;
use agent_client_protocol::Agent;
use ah_scenario_format::{
    ResponseElement, Scenario, TimelineEvent, ToolExecution, extract_prompt_from_input_content,
};
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::{info, warn};

const DEFAULT_SESSION_CREATION_TIMEOUT: Duration = Duration::from_secs(60);
const OPENCODE_SESSION_CREATION_TIMEOUT: Duration = Duration::from_secs(150);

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
#[derive(Debug, Clone, Copy)]
pub struct AfterTurnContext {
    pub agent_type: AgentType,
    pub completed_turn_index: usize,
    pub total_turns: usize,
}

pub type AfterTurnHook =
    Arc<dyn Fn(AfterTurnContext) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

const DEFAULT_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const OPENCODE_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(150);
const SINGLE_TURN_SCENARIO_TIMEOUT: Duration = Duration::from_secs(150);
const ADDITIONAL_TURN_TIMEOUT: Duration = Duration::from_secs(130);

fn agent_workspace_base(agent_type: AgentType, default_base: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    if agent_type == AgentType::Codex && default_base.starts_with("/dev") {
        // Codex ACP delegates commands to Codex's bundled Linux sandbox:
        // https://github.com/openai/codex/tree/main/codex-rs/linux-sandbox
        // The pinned sandbox reconstructs `/dev` after preparing its writable
        // workspace mounts. A workspace below `/dev/shm` therefore exists for
        // the ACP server but is hidden from unified-exec children. Keep only
        // affected Codex workspaces on the sandbox-compatible `/tmp` mount.
        return PathBuf::from("/tmp");
    }

    // The Codex `/dev` workaround above is the only reader of `agent_type`, and
    // it is Linux-only; keep the parameter live on other platforms.
    #[cfg(not(target_os = "linux"))]
    let _ = agent_type;

    default_base.to_path_buf()
}

fn create_agent_workspace_in(agent_type: AgentType, default_base: &Path) -> Result<TempDir> {
    let workspace_base = agent_workspace_base(agent_type, default_base);
    tempfile::Builder::new()
        .prefix("ah-agent-")
        .tempdir_in(&workspace_base)
        .with_context(|| {
            format!(
                "Failed to create {:?} workspace in {} (suite temp root: {})",
                agent_type,
                workspace_base.display(),
                default_base.display()
            )
        })
}

fn create_agent_workspace(agent_type: AgentType) -> Result<TempDir> {
    create_agent_workspace_in(agent_type, &std::env::temp_dir())
}

fn initialize_timeout(agent_type: AgentType) -> Duration {
    match agent_type {
        AgentType::OpenCode => OPENCODE_INITIALIZE_TIMEOUT,
        _ => DEFAULT_INITIALIZE_TIMEOUT,
    }
}

fn session_creation_timeout(agent_type: AgentType) -> Duration {
    match agent_type {
        AgentType::OpenCode => OPENCODE_SESSION_CREATION_TIMEOUT,
        _ => DEFAULT_SESSION_CREATION_TIMEOUT,
    }
}

fn agent_scenario_timeout(agent_type: AgentType, scenario: &Scenario) -> Duration {
    scenario_test_timeout(scenario)
        + initialize_timeout(agent_type).saturating_sub(DEFAULT_INITIALIZE_TIMEOUT)
        + session_creation_timeout(agent_type).saturating_sub(DEFAULT_SESSION_CREATION_TIMEOUT)
}

#[derive(Clone, Default)]
pub struct AgentScenarioTestOptions {
    pub after_turn_hook: Option<AfterTurnHook>,
    /// Agent-Question-Automation **M8**: install a park-and-hold delegate for a
    /// blocking `request_permission`, so the real agent parks on the question and
    /// its release is driven through the production `Session::deliver` →
    /// `answer_question` bridge rather than answered synchronously in the ACP
    /// handler. See [`crate::BlockingQuestionDelegate`].
    pub blocking_question_delegate: Option<Arc<dyn crate::BlockingQuestionDelegate>>,
    /// Agent-Question-Automation **M8**: when set, DO NOT auto-switch Codex to
    /// the writable `auto` session mode. Codex's `auto` mode runs sandboxed
    /// commands without asking, so a gated in-sandbox operation never surfaces a
    /// blocking `request_permission`. Leaving Codex in its default
    /// approval-gating mode makes it ask before the sensitive operation — the
    /// park point the M8 pipe exercises.
    pub skip_codex_writable_mode: bool,
}

pub async fn run_agent_scenario_test(agent_type: AgentType, scenario_path: &Path) -> Result<()> {
    run_agent_scenario_test_with_options(
        agent_type,
        scenario_path,
        AgentScenarioTestOptions::default(),
    )
    .await
}

pub async fn run_agent_scenario_test_with_options(
    agent_type: AgentType,
    scenario_path: &Path,
    options: AgentScenarioTestOptions,
) -> Result<()> {
    info!(
        "Running scenario {} for agent {:?}",
        scenario_path.display(),
        agent_type
    );

    // 1. Check agent availability
    let temp_dir = create_agent_workspace(agent_type)?;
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
    // Agent-Question-Automation M8: install the park-and-hold delegate so a
    // blocking permission request parks the real agent and is released only
    // through the production `Session::deliver` → `answer_question` bridge.
    if let Some(delegate) = options.blocking_question_delegate.clone() {
        context.lock().await.blocking_question_delegate = Some(delegate);
    }
    let scenario_timeout = {
        let ctx = context.lock().await;
        agent_scenario_timeout(agent_type, &ctx.scenario)
    };

    // 3. Setup orchestrator and temp directory
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(temp_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    // 4-5. Spawn proxy (if needed) and agent
    // MockAgent doesn't need the proxy because it replays scenarios directly
    let agent = if agent_type.requires_proxy() {
        info!("Spawning LLM API Proxy for {:?}...", agent_type);
        let proxy_request_log = proxy_request_log_path(agent_type, scenario_path)
            .context("Failed to prepare proxy request log path")?;
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(
                scenario_path,
                0,
                agent_type,
                None,
                proxy_request_log.as_deref(),
            )
            .await
            .context("Failed to spawn proxy")?;
        let port = proxy.port();
        info!("Proxy spawned successfully on port {}", port);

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
    let test_result = match tokio::time::timeout(
        scenario_timeout,
        local.run_until(async {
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
            let initialize_timeout = initialize_timeout(agent_type);
            let _init_response = tokio::time::timeout(
                initialize_timeout,
                connection.initialize(acp::InitializeRequest {
                    protocol_version: acp::VERSION,
                    client_capabilities: acp::ClientCapabilities::default(),
                    meta: None,
                }),
            )
            .await
            .with_context(|| format!("Initialize timed out after {initialize_timeout:?}"))?
            .context("Initialize failed")?;
            info!("Initialize successful");

            // 7. Authenticate if required
            let caps = agent_type.capabilities();
            if caps.requires_auth {
                if agent_type.acp_authenticate_method_id().is_some() {
                    info!("Agent requires authentication, authenticating...");
                    authenticate_agent(agent_type, &connection)
                        .await
                        .context("Authentication failed")?;
                    info!("Authentication successful");
                } else {
                    info!("Agent requires authentication; using pre-seeded credentials");
                }
            }

            // 8. Create session (with timeout to avoid hanging on unresponsive agents)
            info!("Creating session...");
            let new_session_meta = agent_type.acp_new_session_meta();
            let session_timeout = session_creation_timeout(agent_type);
            let session_response = tokio::time::timeout(
                session_timeout,
                connection.new_session(acp::NewSessionRequest {
                    cwd: temp_dir.path().to_path_buf(),
                    mcp_servers: vec![],
                    meta: new_session_meta,
                }),
            )
            .await
            .with_context(|| format!("Session creation timed out after {session_timeout:?}"))?
            .context("Failed to create session")?;
            let session_id = session_response.session_id.clone();
            info!("Session created: {}", session_id.0);

            set_default_session_model(agent_type, &connection, &session_id)
                .await
                .context("Failed to set default session model")?;
            if !options.skip_codex_writable_mode {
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

            // 9. Execute every user turn from the scenario. A multi-turn
            // scenario is only meaningful if each `userInputs` block drives an
            // ACP `session/prompt` request on the same session.
            let turns = {
                let ctx = context.lock().await;
                scenario_turns(&ctx.scenario)
            };

            for (turn_idx, turn) in turns.iter().enumerate() {
                let update_start = {
                    let ctx = context.lock().await;
                    ctx.tool_call_updates.len()
                };

                info!(
                    "Sending prompt turn {}/{} from scenario: {}",
                    turn_idx + 1,
                    turns.len(),
                    turn.prompt
                );

                let prompt_response = send_prompt_turn(&connection, &session_id, turn, &context)
                    .await
                    .with_context(|| format!("Prompt turn {} failed", turn_idx + 1))?;

                info!(
                    "Prompt turn {}/{} response received: stop_reason={:?}",
                    turn_idx + 1,
                    turns.len(),
                    prompt_response.stop_reason
                );

                let expected_tools = {
                    let ctx = context.lock().await;
                    assert_prompt_response_matches_turn(
                        agent_type,
                        turn,
                        prompt_response.stop_reason,
                    )?;
                    expected_tool_uses_for_turn(&ctx.scenario, turn.timeline_index)
                };
                wait_for_scenario_tool_completion_statuses(&context, &expected_tools, update_start)
                    .await;

                if agent_type == AgentType::Codex
                    && prompt_response.stop_reason == acp::StopReason::EndTurn
                {
                    let mut ctx = context.lock().await;
                    record_codex_unified_exec_completions_after_end_turn(
                        &mut ctx,
                        &expected_tools,
                        update_start,
                    )
                    .context("Codex unified-exec completion evidence was invalid")?;
                }

                let ctx = context.lock().await;
                assert_scenario_tool_execution_for_expected(&ctx, &expected_tools, update_start)?;
                assert_scenario_file_effects_for_expected(&ctx, &expected_tools)
                    .context("Scenario file-effect assertions failed")?;
                drop(ctx);

                if let Some(after_turn_hook) = options.after_turn_hook.as_ref() {
                    after_turn_hook(AfterTurnContext {
                        agent_type,
                        completed_turn_index: turn_idx,
                        total_turns: turns.len(),
                    })
                    .await
                    .with_context(|| {
                        format!("after-turn hook failed after turn {}", turn_idx + 1)
                    })?;
                }
            }

            info!("Test completed successfully for agent {:?}", agent_type);
            Ok::<(), anyhow::Error>(())
        }),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "Agent scenario timed out after {:?} for {:?} running {}",
            scenario_timeout,
            agent_type,
            scenario_path.display()
        )),
    };

    // 10. Cleanup
    info!("Cleaning up...");
    if let Err(err) = agent.kill().await {
        warn!("Failed to kill agent PID {}: {}", agent.pid(), err);
    }
    orchestrator.cleanup().await.context("Failed to cleanup orchestrator")?;

    // Return the test result
    test_result
}

fn proxy_request_log_path(agent_type: AgentType, scenario_path: &Path) -> Result<Option<PathBuf>> {
    let Some(log_dir) = std::env::var_os("AHR_E2E_PROXY_REQUEST_LOG_DIR") else {
        return Ok(None);
    };

    let log_dir = PathBuf::from(log_dir);
    std::fs::create_dir_all(&log_dir).with_context(|| {
        format!(
            "Failed to create proxy request log dir {}",
            log_dir.display()
        )
    })?;

    let scenario_name =
        scenario_path.file_stem().and_then(|name| name.to_str()).unwrap_or("scenario");
    let agent_name = format!("{agent_type:?}").to_ascii_lowercase();
    let file_name = format!(
        "{}-{}-{}.ndjson",
        sanitize_log_component(&agent_name),
        sanitize_log_component(scenario_name),
        uuid::Uuid::new_v4()
    );

    let path = log_dir.join(file_name);
    info!("Proxy request log enabled: {}", path.display());
    Ok(Some(path))
}

fn sanitize_log_component(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();

    sanitized.trim_matches('-').to_string()
}

#[derive(Debug, Clone)]
struct ExpectedToolUse {
    tool_name: String,
    tool_call_id: Option<String>,
    status: String,
    args: std::collections::HashMap<String, serde_yaml::Value>,
    result: Option<serde_yaml::Value>,
    tool_execution: Option<ToolExecution>,
}

#[derive(Debug, Clone)]
struct ScenarioTurn {
    timeline_index: usize,
    prompt: String,
    expected_stop_reason: Option<acp::StopReason>,
    cancel_session: bool,
}

async fn send_prompt_turn(
    connection: &impl acp::Agent,
    session_id: &acp::SessionId,
    turn: &ScenarioTurn,
    context: &Arc<Mutex<TestContext>>,
) -> Result<acp::PromptResponse> {
    let prompt_request = acp::PromptRequest {
        session_id: session_id.clone(),
        prompt: vec![acp::ContentBlock::Text(acp::TextContent {
            text: turn.prompt.clone(),
            annotations: None,
            meta: None,
        })],
        meta: None,
    };

    let prompt_future = connection.prompt(prompt_request);
    tokio::pin!(prompt_future);

    if turn.cancel_session {
        let baseline = cancel_activity_baseline(context).await;
        tokio::select! {
            response = &mut prompt_future => {
                return response.context("Prompt failed before cancellation could be sent");
            }
            observed = wait_for_cancel_ready_activity(context, baseline, Duration::from_secs(10)) => {
                anyhow::ensure!(
                    observed,
                    "No streamed agent activity observed before cancellation for prompt turn: {}",
                    turn.prompt
                );
            }
        }

        info!("Sending session/cancel for prompt turn: {}", turn.prompt);
        connection
            .cancel(acp::CancelNotification {
                session_id: session_id.clone(),
                meta: None,
            })
            .await
            .context("session/cancel failed")?;
    }

    tokio::time::timeout(Duration::from_secs(120), prompt_future)
        .await
        .context("Prompt timed out after 120s")?
        .context("Prompt failed")
}

#[derive(Debug, Clone, Copy)]
struct CancelActivityBaseline {
    thought_chunks: usize,
    agent_message_chunks: usize,
    tool_call_updates: usize,
}

async fn cancel_activity_baseline(context: &Arc<Mutex<TestContext>>) -> CancelActivityBaseline {
    let ctx = context.lock().await;
    CancelActivityBaseline {
        thought_chunks: ctx.thought_chunks.len(),
        agent_message_chunks: ctx.agent_message_chunks.len(),
        tool_call_updates: ctx.tool_call_updates.len(),
    }
}

async fn wait_for_cancel_ready_activity(
    context: &Arc<Mutex<TestContext>>,
    baseline: CancelActivityBaseline,
    timeout_duration: Duration,
) -> bool {
    let started_at = std::time::Instant::now();

    loop {
        {
            let ctx = context.lock().await;
            if ctx.thought_chunks.len() > baseline.thought_chunks
                || ctx.agent_message_chunks.len() > baseline.agent_message_chunks
                || ctx.tool_call_updates.len() > baseline.tool_call_updates
            {
                return true;
            }
        }

        if started_at.elapsed() >= timeout_duration {
            return false;
        }

        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_prompt_response_matches_turn(
    agent_type: AgentType,
    turn: &ScenarioTurn,
    actual: acp::StopReason,
) -> Result<()> {
    let Some(expected) = turn.expected_stop_reason else {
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

#[cfg(test)]
fn expected_prompt_stop_reason(scenario: &Scenario) -> Option<acp::StopReason> {
    scenario_turns(scenario)
        .into_iter()
        .next()
        .and_then(|turn| turn.expected_stop_reason)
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

#[cfg(test)]
fn expected_tool_uses(scenario: &Scenario) -> Vec<ExpectedToolUse> {
    let Some(turn) = scenario_turns(scenario).into_iter().next() else {
        return Vec::new();
    };
    expected_tool_uses_for_turn(scenario, turn.timeline_index)
}

fn expected_tool_uses_for_scenario(scenario: &Scenario) -> Vec<ExpectedToolUse> {
    let mut tools = Vec::new();

    for tagged in &scenario.timeline {
        collect_expected_tool_uses_from_event(&tagged.event, &mut tools);
    }

    tools
}

fn expected_tool_uses_for_turn(
    scenario: &Scenario,
    user_inputs_idx: usize,
) -> Vec<ExpectedToolUse> {
    let mut tools = Vec::new();
    let start_idx = user_inputs_idx.saturating_add(1);

    for tagged in scenario.timeline.iter().skip(start_idx) {
        if matches!(&tagged.event, TimelineEvent::UserInputs { .. }) {
            break;
        }
        collect_expected_tool_uses_from_event(&tagged.event, &mut tools);
    }

    tools
}

fn scenario_turns(scenario: &Scenario) -> Vec<ScenarioTurn> {
    let mut turns = Vec::new();

    for (idx, tagged) in scenario.timeline.iter().enumerate() {
        let TimelineEvent::UserInputs { user_inputs } = &tagged.event else {
            continue;
        };

        for input in user_inputs {
            let Some(prompt) =
                extract_prompt_from_input_content(&input.input).filter(|p| !p.trim().is_empty())
            else {
                continue;
            };
            let expected_stop_reason = input
                .expected_response
                .as_ref()
                .and_then(|expected| expected.stop_reason.as_deref())
                .and_then(parse_stop_reason);
            turns.push(ScenarioTurn {
                timeline_index: idx,
                prompt,
                expected_stop_reason,
                cancel_session: turn_has_cancel_before_next_user_input(scenario, idx),
            });
        }
    }

    if turns.is_empty() {
        if let Some(prompt) = scenario.effective_initial_prompt() {
            turns.push(ScenarioTurn {
                timeline_index: 0,
                prompt,
                expected_stop_reason: None,
                cancel_session: false,
            });
        }
    }

    turns
}

fn scenario_test_timeout(scenario: &Scenario) -> Duration {
    scenario_test_timeout_for_turn_count(scenario_turns(scenario).len())
}

fn scenario_test_timeout_for_turn_count(turn_count: usize) -> Duration {
    let additional_turns = turn_count.saturating_sub(1) as u32;
    SINGLE_TURN_SCENARIO_TIMEOUT + ADDITIONAL_TURN_TIMEOUT * additional_turns
}

fn turn_has_cancel_before_next_user_input(scenario: &Scenario, user_inputs_idx: usize) -> bool {
    for tagged in scenario.timeline.iter().skip(user_inputs_idx + 1) {
        match &tagged.event {
            TimelineEvent::UserInputs { .. } => return false,
            TimelineEvent::UserCancelSession { .. } => return true,
            _ => {}
        }
    }

    false
}

fn collect_expected_tool_uses_from_event(event: &TimelineEvent, tools: &mut Vec<ExpectedToolUse>) {
    match event {
        TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
            tools.push(ExpectedToolUse {
                tool_name: agent_tool_use.tool_name.clone(),
                tool_call_id: agent_tool_use.tool_call_id.clone(),
                status: agent_tool_use.status.clone().unwrap_or_else(|| "ok".to_string()),
                args: agent_tool_use.args.clone(),
                result: agent_tool_use.result.clone(),
                tool_execution: agent_tool_use.tool_execution.clone(),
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
                        result: agent_tool_use.result.clone(),
                        tool_execution: agent_tool_use.tool_execution.clone(),
                    });
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
fn assert_scenario_tool_execution(ctx: &TestContext) -> Result<()> {
    let expected_tools = expected_tool_uses(&ctx.scenario);
    assert_scenario_tool_execution_for_expected(ctx, &expected_tools, 0)
}

fn assert_scenario_tool_execution_for_expected(
    ctx: &TestContext,
    expected_tools: &[ExpectedToolUse],
    update_start: usize,
) -> Result<()> {
    if expected_tools.is_empty() {
        return Ok(());
    }

    let observed_updates = ctx.tool_call_updates.iter().skip(update_start).collect::<Vec<_>>();

    anyhow::ensure!(
        !observed_updates.is_empty(),
        "Scenario expected {} tool call(s), but the agent emitted no ACP tool call updates",
        expected_tools.len()
    );

    let expected_failure_ids: HashSet<&str> = expected_tools
        .iter()
        .filter(|tool| expected_status_is_failure(&tool.status))
        .filter_map(|tool| tool.tool_call_id.as_deref())
        .collect();

    for update in &observed_updates {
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

    for expected in expected_tools {
        let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
            continue;
        };
        let updates = observed_updates
            .iter()
            .copied()
            .filter(|update| update.tool_call_id == tool_call_id)
            .collect::<Vec<_>>();
        anyhow::ensure!(
            !updates.is_empty(),
            "Expected scenario tool `{}` with toolCallId `{}` was not executed by the agent",
            expected.tool_name,
            tool_call_id
        );

        let expected_completion_status = if expected_status_is_failure(&expected.status) {
            agent_client_protocol_schema::ToolCallStatus::Failed
        } else {
            agent_client_protocol_schema::ToolCallStatus::Completed
        };

        anyhow::ensure!(
            updates.iter().any(|update| update.status == Some(expected_completion_status)),
            "Expected scenario tool `{}` with toolCallId `{}` to reach {:?}; observed statuses: {:?}",
            expected.tool_name,
            tool_call_id,
            expected_completion_status,
            updates.iter().map(|update| update.status).collect::<Vec<_>>()
        );
    }

    Ok(())
}

async fn wait_for_scenario_tool_completion_statuses(
    context: &Arc<Mutex<TestContext>>,
    expected_tools: &[ExpectedToolUse],
    update_start: usize,
) -> bool {
    // 30s gives ample headroom under heavy `just test-rust` parallel load
    // (3+ agents launched serially in matrix tests, each waiting on this
    // budget); standalone the loop returns as soon as the agent emits the
    // expected `Completed` tool-call update.
    wait_for_scenario_tool_completion_statuses_with_timeout(
        context,
        expected_tools,
        update_start,
        Duration::from_secs(30),
    )
    .await
}

async fn wait_for_scenario_tool_completion_statuses_with_timeout(
    context: &Arc<Mutex<TestContext>>,
    expected_tools: &[ExpectedToolUse],
    update_start: usize,
    timeout: Duration,
) -> bool {
    if expected_tools.is_empty() {
        return true;
    }

    let started_at = std::time::Instant::now();

    loop {
        {
            let mut ctx = context.lock().await;
            record_file_effect_tool_completions_for_observed_side_effects(
                &mut ctx,
                expected_tools,
                update_start,
            );
            if expected_tool_completion_statuses_observed(&ctx, expected_tools, update_start) {
                return true;
            }
        }

        if started_at.elapsed() >= timeout {
            return false;
        }

        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn expected_tool_completion_statuses_observed(
    ctx: &TestContext,
    expected_tools: &[ExpectedToolUse],
    update_start: usize,
) -> bool {
    let observed_updates = ctx.tool_call_updates.iter().skip(update_start).collect::<Vec<_>>();

    for expected in expected_tools {
        let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
            continue;
        };

        let expected_completion_status = if expected_status_is_failure(&expected.status) {
            agent_client_protocol_schema::ToolCallStatus::Failed
        } else {
            agent_client_protocol_schema::ToolCallStatus::Completed
        };

        let has_completion_status = observed_updates.iter().any(|update| {
            update.tool_call_id == tool_call_id && update.status == Some(expected_completion_status)
        });
        if !has_completion_status {
            return false;
        }
    }

    true
}

fn record_file_effect_tool_completions_for_observed_side_effects(
    ctx: &mut TestContext,
    expected_tools: &[ExpectedToolUse],
    update_start: usize,
) {
    for expected in expected_tools {
        if expected_status_is_failure(&expected.status) {
            continue;
        }

        if !matches!(
            expected.tool_name.as_str(),
            "writeFile" | "write_file" | "editFile" | "edit_file"
        ) {
            continue;
        }

        let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
            continue;
        };

        let observed_updates = ctx.tool_call_updates.iter().skip(update_start);
        let mut saw_tool_call = false;
        let mut already_terminal = false;
        for update in observed_updates {
            if update.tool_call_id != tool_call_id {
                continue;
            }
            saw_tool_call = true;
            if matches!(
                update.status,
                Some(agent_client_protocol_schema::ToolCallStatus::Completed)
                    | Some(agent_client_protocol_schema::ToolCallStatus::Failed)
            ) {
                already_terminal = true;
                break;
            }
        }
        if already_terminal || !saw_tool_call || !file_effect_observed(ctx, expected) {
            continue;
        }

        tracing::debug!(
            "Recording synthetic Completed status for observed file effect: tool_call_id={}",
            tool_call_id
        );
        record_synthetic_tool_completion(
            ctx,
            tool_call_id,
            agent_client_protocol_schema::ToolCallStatus::Completed,
            "observed file effect completed",
        );
    }
}

fn file_effect_observed(ctx: &TestContext, expected: &ExpectedToolUse) -> bool {
    match expected.tool_name.as_str() {
        "writeFile" | "write_file" => write_file_effect_observed(ctx, expected),
        "editFile" | "edit_file" => edit_file_effect_observed(ctx, expected),
        _ => false,
    }
}

fn write_file_effect_observed(ctx: &TestContext, expected: &ExpectedToolUse) -> bool {
    let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
        return false;
    };
    let Some(content) = first_string_arg(&expected.args, &["text", "content"]) else {
        return false;
    };

    std::fs::read_to_string(ctx.config.working_directory.join(path))
        .is_ok_and(|actual| actual == content)
}

fn edit_file_effect_observed(ctx: &TestContext, expected: &ExpectedToolUse) -> bool {
    let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
        return false;
    };
    let Some(old_string) = first_string_arg(&expected.args, &["old_string", "old_str"]) else {
        return false;
    };
    let Some(new_string) = first_string_arg(&expected.args, &["new_string", "new_str"]) else {
        return false;
    };

    std::fs::read_to_string(ctx.config.working_directory.join(path)).is_ok_and(|actual| {
        actual.contains(new_string) && (old_string == new_string || !actual.contains(old_string))
    })
}

fn record_codex_unified_exec_completions_after_end_turn(
    ctx: &mut TestContext,
    expected_tools: &[ExpectedToolUse],
    update_start: usize,
) -> Result<()> {
    for expected in expected_tools {
        if expected_status_is_failure(&expected.status) {
            continue;
        }

        let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
            continue;
        };

        let observed_updates =
            ctx.tool_call_updates.iter().skip(update_start).cloned().collect::<Vec<_>>();
        if observed_updates.iter().any(|update| {
            update.tool_call_id == tool_call_id
                && matches!(
                    update.status,
                    Some(agent_client_protocol_schema::ToolCallStatus::Completed)
                        | Some(agent_client_protocol_schema::ToolCallStatus::Failed)
                )
        }) {
            continue;
        }

        let Some(raw_input) = observed_updates
            .iter()
            .filter(|update| update.tool_call_id == tool_call_id)
            .find_map(|update| update.raw_input.as_ref())
        else {
            continue;
        };

        if !codex_unified_exec_matches_expected(raw_input, expected) {
            continue;
        }

        assert_codex_unified_exec_completion_evidence(ctx, expected, &observed_updates)
            .with_context(|| {
                format!(
                    "missing strong completion evidence for Codex unified exec tool `{}` ({})",
                    expected.tool_name, tool_call_id
                )
            })?;

        record_synthetic_tool_completion(
            ctx,
            tool_call_id,
            agent_client_protocol_schema::ToolCallStatus::Completed,
            "codex unified_exec_startup completed before EndTurn",
        );
    }

    Ok(())
}

fn codex_unified_exec_matches_expected(
    raw_input: &serde_json::Value,
    expected: &ExpectedToolUse,
) -> bool {
    if raw_input.get("source").and_then(serde_json::Value::as_str) != Some("unified_exec_startup") {
        return false;
    }

    let haystack = raw_input_string_haystack(raw_input);
    match expected.tool_name.as_str() {
        "runCmd" => first_string_arg(&expected.args, &["command", "cmd"])
            .is_some_and(|command| haystack.contains(command)),
        "readFile" | "read_file" => first_string_arg(&expected.args, &["path", "file_path"])
            .is_some_and(|path| {
                haystack.contains(path)
                    && (haystack.contains("cat ")
                        || haystack.contains("sed ")
                        || haystack.contains("read_text")
                        || haystack.contains("read_to_string"))
            }),
        "writeFile" | "write_file" => {
            let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
                return false;
            };
            let Some(content) = first_string_arg(&expected.args, &["text", "content"]) else {
                return false;
            };
            haystack.contains(path)
                && haystack_contains_content_literal(&haystack, content)
                && haystack.contains("path.write_text(")
        }
        "editFile" | "edit_file" => {
            let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
                return false;
            };
            let Some(old_string) = first_string_arg(&expected.args, &["old_string", "old_str"])
            else {
                return false;
            };
            let Some(new_string) = first_string_arg(&expected.args, &["new_string", "new_str"])
            else {
                return false;
            };
            haystack.contains(path)
                && haystack.contains(old_string)
                && haystack.contains(new_string)
                && haystack.contains("text.replace(")
        }
        _ => false,
    }
}

fn haystack_contains_content_literal(haystack: &str, content: &str) -> bool {
    if haystack.contains(content) {
        return true;
    }

    // Codex unified exec can embed expected file contents inside a shell
    // command that executes `python3 -c`. The ACP raw_input then contains the
    // Python string literal representation instead of the decoded file bytes,
    // so quoted text such as Python docstrings is backslash-escaped. This only
    // selects the observed tool call; `assert_write_file_effect` still verifies
    // the exact on-disk content.
    serde_json::to_string(content)
        .ok()
        .and_then(|encoded| {
            encoded.strip_prefix('"').and_then(|s| s.strip_suffix('"')).map(str::to_owned)
        })
        .is_some_and(|encoded_content| haystack.contains(&encoded_content))
}

fn raw_input_string_haystack(raw_input: &serde_json::Value) -> String {
    let mut strings = Vec::new();
    collect_json_strings(raw_input, &mut strings);
    strings.join("\n")
}

fn collect_json_strings(value: &serde_json::Value, strings: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => strings.push(text.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_strings(item, strings);
            }
        }
        serde_json::Value::Object(map) => {
            for value in map.values() {
                collect_json_strings(value, strings);
            }
        }
        _ => {}
    }
}

fn assert_codex_unified_exec_completion_evidence(
    ctx: &TestContext,
    expected: &ExpectedToolUse,
    observed_updates: &[crate::ToolCallUpdateRecord],
) -> Result<()> {
    match expected.tool_name.as_str() {
        "readFile" | "read_file" => {
            assert_codex_read_file_output_evidence(ctx, expected, observed_updates)
        }
        "writeFile" | "write_file" => assert_write_file_effect(ctx, expected),
        "editFile" | "edit_file" => assert_edit_file_effect(ctx, expected),
        "runCmd" => assert_codex_run_command_output_evidence(expected, observed_updates),
        _ => Ok(()),
    }
}

fn assert_codex_read_file_output_evidence(
    ctx: &TestContext,
    expected: &ExpectedToolUse,
    observed_updates: &[crate::ToolCallUpdateRecord],
) -> Result<()> {
    let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
        return Ok(());
    };
    let Some(path) = first_string_arg(&expected.args, &["path", "file_path"]) else {
        return Ok(());
    };

    let expected_content = expected
        .result
        .as_ref()
        .and_then(serde_yaml_scalar_text)
        .map(str::to_string)
        .or_else(|| ctx.filesystem_manager.expected_content(path).cloned())
        .or_else(|| std::fs::read_to_string(ctx.config.working_directory.join(path)).ok());

    let Some(expected_content) = expected_content else {
        anyhow::bail!(
            "Codex unified exec readFile `{}` has no scenario or workspace content to validate against",
            tool_call_id
        );
    };
    let expected_content = expected_content.trim();
    anyhow::ensure!(
        !expected_content.is_empty(),
        "Codex unified exec readFile `{}` expected empty content, which is not strong completion evidence",
        tool_call_id
    );

    let output = observed_tool_output_text(tool_call_id, observed_updates);
    if output.trim().is_empty() {
        return assert_codex_read_file_without_output_evidence(
            ctx,
            tool_call_id,
            path,
            expected_content,
            observed_updates,
        );
    }

    anyhow::ensure!(
        !output.lines().all(|line| line.trim_start().starts_with("terminal:")),
        "Codex unified exec readFile `{}` only exposed terminal references, not file content",
        tool_call_id
    );
    anyhow::ensure!(
        output.contains(expected_content),
        "Codex unified exec readFile `{}` output did not contain expected content {:?}; observed {:?}",
        tool_call_id,
        expected_content,
        output
    );

    Ok(())
}

fn assert_codex_read_file_without_output_evidence(
    ctx: &TestContext,
    tool_call_id: &str,
    path: &str,
    expected_content: &str,
    observed_updates: &[crate::ToolCallUpdateRecord],
) -> Result<()> {
    let workspace_path = ctx.config.working_directory.join(path);
    let workspace_content = std::fs::read_to_string(&workspace_path).with_context(|| {
        format!(
            "Codex unified exec readFile `{tool_call_id}` produced no observable file content and could not read workspace file {}",
            workspace_path.display()
        )
    })?;
    anyhow::ensure!(
        workspace_content.contains(expected_content)
            || workspace_content.trim() == expected_content,
        "Codex unified exec readFile `{}` produced no observable file content and workspace file {} did not contain expected content {:?}; workspace content was {:?}",
        tool_call_id,
        workspace_path.display(),
        expected_content,
        workspace_content
    );

    let Some(tool_started_at) = observed_updates
        .iter()
        .filter(|update| update.tool_call_id == tool_call_id)
        .map(|update| update.timestamp)
        .min()
    else {
        anyhow::bail!(
            "Codex unified exec readFile `{}` produced no observable file content and had no timestamped tool call evidence",
            tool_call_id
        );
    };

    let response_after_tool = ctx
        .agent_message_chunks
        .iter()
        .filter(|chunk| chunk.timestamp >= tool_started_at)
        .map(|chunk| chunk.content.as_str())
        .collect::<String>();
    anyhow::ensure!(
        !response_after_tool.trim().is_empty(),
        "Codex unified exec readFile `{}` produced no observable file content and no post-tool assistant response",
        tool_call_id
    );

    let expected_tokens = salient_content_tokens(expected_content);
    anyhow::ensure!(
        !expected_tokens.is_empty(),
        "Codex unified exec readFile `{}` produced no observable file content and expected content {:?} has no salient token for assistant-response validation",
        tool_call_id,
        expected_content
    );

    let response_lower = response_after_tool.to_lowercase();
    anyhow::ensure!(
        expected_tokens.iter().any(|token| response_lower.contains(token)),
        "Codex unified exec readFile `{}` produced no observable file content and the post-tool assistant response did not reference expected content tokens {:?}; response was {:?}",
        tool_call_id,
        expected_tokens,
        response_after_tool
    );

    Ok(())
}

fn salient_content_tokens(text: &str) -> Vec<String> {
    let mut tokens = text
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .map(str::trim)
        .filter(|token| token.len() >= 4)
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    tokens.sort();
    tokens.dedup();
    tokens
}

fn assert_codex_run_command_output_evidence(
    expected: &ExpectedToolUse,
    observed_updates: &[crate::ToolCallUpdateRecord],
) -> Result<()> {
    let Some(tool_call_id) = expected.tool_call_id.as_deref() else {
        return Ok(());
    };

    if let Some(tool_execution) = &expected.tool_execution {
        let expected_exit_code = tool_execution
            .events
            .iter()
            .filter(|event| event.kind == "completion")
            .find_map(|event| event.exit_code)
            .unwrap_or(0);
        anyhow::ensure!(
            expected_exit_code == 0,
            "Codex unified exec cannot synthesize a successful runCmd completion for expected non-zero exit code {expected_exit_code}"
        );
    }

    let output = observed_tool_output_text(tool_call_id, observed_updates);
    anyhow::ensure!(
        !output.trim().is_empty(),
        "Codex unified exec runCmd `{}` produced no observable tool output",
        tool_call_id
    );
    anyhow::ensure!(
        !output.lines().all(|line| line.trim_start().starts_with("terminal:")),
        "Codex unified exec runCmd `{}` only exposed terminal references, not command output",
        tool_call_id
    );

    let expected_output_texts = expected_run_command_output_texts(expected);
    anyhow::ensure!(
        !expected_output_texts.is_empty(),
        "Codex unified exec runCmd `{}` has no expected scenario output to validate against",
        tool_call_id
    );
    anyhow::ensure!(
        expected_output_texts
            .iter()
            .any(|expected_output| output.contains(expected_output)),
        "Codex unified exec runCmd `{}` output did not contain expected scenario output {:?}; observed {:?}",
        tool_call_id,
        expected_output_texts,
        output
    );

    Ok(())
}

fn expected_run_command_output_texts(expected: &ExpectedToolUse) -> Vec<String> {
    let mut texts = Vec::new();

    if let Some(tool_execution) = &expected.tool_execution {
        texts.extend(
            tool_execution
                .events
                .iter()
                .filter(|event| matches!(event.kind.as_str(), "stdout" | "stderr"))
                .filter_map(|event| event.content.as_deref())
                .map(str::trim)
                .filter(|content| !content.is_empty())
                .map(str::to_string),
        );
    }

    if let Some(result) = expected.result.as_ref().and_then(serde_yaml_scalar_text) {
        let result = result.trim();
        if !result.is_empty() {
            texts.push(result.to_string());
        }
    }

    texts.sort();
    texts.dedup();
    texts
}

fn observed_tool_output_text(
    tool_call_id: &str,
    observed_updates: &[crate::ToolCallUpdateRecord],
) -> String {
    observed_updates
        .iter()
        .filter(|update| update.tool_call_id == tool_call_id)
        .filter_map(|update| update.content_text.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

fn serde_yaml_scalar_text(value: &serde_yaml::Value) -> Option<&str> {
    match value {
        serde_yaml::Value::String(text) => Some(text),
        _ => None,
    }
}

fn record_synthetic_tool_completion(
    ctx: &mut TestContext,
    tool_call_id: &str,
    status: agent_client_protocol_schema::ToolCallStatus,
    title: &str,
) {
    let already_terminal = ctx.tool_call_updates.iter().any(|update| {
        update.tool_call_id == tool_call_id
            && matches!(
                update.status,
                Some(agent_client_protocol_schema::ToolCallStatus::Completed)
                    | Some(agent_client_protocol_schema::ToolCallStatus::Failed)
            )
    });
    if already_terminal {
        return;
    }

    ctx.tool_call_updates.push(crate::ToolCallUpdateRecord {
        session_id: String::new(),
        tool_call_id: tool_call_id.to_string(),
        status: Some(status),
        title: Some(title.to_string()),
        kind: None,
        has_content: false,
        has_locations: false,
        has_raw_input: false,
        has_raw_output: true,
        raw_input: None,
        raw_output: Some(serde_json::json!({
            "source": "acp-client-test-harness",
            "evidence": title,
        })),
        content_text: None,
        timestamp: std::time::Instant::now(),
    });
}

fn expected_status_is_failure(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "error" | "failed" | "failure"
    )
}

#[cfg(test)]
fn assert_scenario_file_effects(ctx: &TestContext) -> Result<()> {
    let expected_tools = expected_tool_uses(&ctx.scenario);
    assert_scenario_file_effects_for_expected(ctx, &expected_tools)
}

fn assert_scenario_file_effects_for_expected(
    ctx: &TestContext,
    expected_tools: &[ExpectedToolUse],
) -> Result<()> {
    for expected in expected_tools {
        if expected_status_is_failure(&expected.status) {
            continue;
        }

        match expected.tool_name.as_str() {
            "writeFile" | "write_file" => assert_write_file_effect(ctx, expected)?,
            "editFile" | "edit_file" => assert_edit_file_effect(ctx, expected)?,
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
    expected_tool_uses_for_scenario(scenario)
        .iter()
        .any(expected_tool_requires_writable_workspace)
}

fn expected_tool_requires_writable_workspace(expected: &ExpectedToolUse) -> bool {
    !expected_status_is_failure(expected.status.as_str())
        && tool_can_write_or_execute_in_workspace(&expected.tool_name)
}

fn tool_can_write_or_execute_in_workspace(tool_name: &str) -> bool {
    let normalized = normalize_tool_name(tool_name);
    matches!(
        normalized.as_str(),
        "write"
            | "writefile"
            | "edit"
            | "editfile"
            | "bash"
            | "shell"
            | "terminal"
            | "exec"
            | "execute"
            | "command"
            | "runcmd"
            | "runcommand"
            | "executecommand"
    ) || normalized.ends_with("writefile")
        || normalized.ends_with("editfile")
        || normalized.ends_with("bash")
        || normalized.ends_with("shell")
        || normalized.ends_with("runcmd")
        || normalized.ends_with("runcommand")
        || normalized.ends_with("executecommand")
}

fn normalize_tool_name(tool_name: &str) -> String {
    tool_name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

/// Authenticate an agent based on its type
///
/// Different agents have different authentication methods:
/// - Codex: Uses "codex-api-key" method
/// - Grok: Uses pre-seeded credentials discovered by the Grok process
/// - Others: No authentication needed
///
/// # Arguments
///
/// * `agent_type` - The agent type to authenticate
/// * `connection` - The ACP connection to use for authentication
async fn authenticate_agent(agent_type: AgentType, connection: &impl acp::Agent) -> Result<()> {
    if let Some(method_id) = agent_type.acp_authenticate_method_id() {
        info!(
            "Authenticating {:?} with {} method...",
            agent_type, method_id
        );
        connection
            .authenticate(acp::AuthenticateRequest {
                method_id: method_id.into(),
                meta: None,
            })
            .await
            .with_context(|| format!("{agent_type:?} authentication failed"))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn codex_workspace_avoids_dev_mount_replacement() {
        let suite_temp_root = Path::new("/dev/shm/agent-harbor-tests");
        assert_eq!(
            agent_workspace_base(AgentType::OpenCode, suite_temp_root),
            suite_temp_root,
            "agents without Codex's mount behavior must retain suite temp isolation"
        );
        let workspace = create_agent_workspace_in(AgentType::Codex, suite_temp_root)
            .expect("create sandbox-compatible Codex workspace");
        let probe_path = workspace.path().join("config.json");
        std::fs::write(&probe_path, r#"{"key":"value"}"#)
            .expect("write Codex workspace visibility probe");
        let observed =
            std::fs::read_to_string(&probe_path).expect("read Codex workspace visibility probe");

        write_test_log(
            "codex_workspace_avoids_dev_mount_replacement",
            &format!(
                "suite_temp_root={}\nworkspace={}\nprobe={}\nobserved={observed}\n",
                suite_temp_root.display(),
                workspace.path().display(),
                probe_path.display()
            ),
        );

        assert!(
            workspace.path().starts_with("/tmp"),
            "Codex workspace below /dev must be relocated outside the replaced mount: {}",
            workspace.path().display()
        );
        assert_eq!(observed, r#"{"key":"value"}"#);
    }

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

    #[test]
    fn opencode_initialize_timeout_allows_full_suite_startup_pressure() {
        assert_eq!(
            initialize_timeout(AgentType::OpenCode),
            OPENCODE_INITIALIZE_TIMEOUT
        );
        assert_eq!(
            initialize_timeout(AgentType::Codex),
            DEFAULT_INITIALIZE_TIMEOUT,
            "other real agents should keep the default initialize deadline"
        );
    }

    #[test]
    fn opencode_session_creation_timeout_allows_full_suite_startup_pressure() {
        assert_eq!(
            session_creation_timeout(AgentType::OpenCode),
            OPENCODE_SESSION_CREATION_TIMEOUT
        );
        assert_eq!(
            session_creation_timeout(AgentType::Codex),
            DEFAULT_SESSION_CREATION_TIMEOUT,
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
    fn test_observed_file_effect_completes_started_write_tool() {
        let scenario: Scenario = serde_yaml::from_str(
            r#"
name: codex_internal_exec_write_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "write preferences"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: writeFile
      toolCallId: write-prefs-1
      args:
        file_path: "preferences.txt"
        content: "favorite_color: blue"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse write scenario");
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        std::fs::write(
            temp_dir.path().join("preferences.txt"),
            "favorite_color: blue",
        )
        .expect("write observed file effect");
        let config = TestConfig::new("write.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update(
            "write-prefs-1",
            agent_client_protocol_schema::ToolCallStatus::InProgress,
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        record_file_effect_tool_completions_for_observed_side_effects(&mut ctx, &expected_tools, 0);

        assert!(
            ctx.tool_call_updates.iter().any(|update| {
                update.tool_call_id == "write-prefs-1"
                    && update.status
                        == Some(agent_client_protocol_schema::ToolCallStatus::Completed)
            }),
            "observed write side effect should synthesize Completed"
        );
        assert_scenario_tool_execution_for_expected(&ctx, &expected_tools, 0)
            .expect("synthetic Completed should satisfy the tool status contract");
        write_test_log(
            "observed_file_effect_completes_started_write_tool",
            "observed file effect synthesized ToolCallStatus::Completed",
        );
    }

    #[test]
    fn test_terminal_tool_output_without_status_is_not_completion() {
        let scenario = run_command_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("terminal.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_optional(
            "terminal-ls-1",
            Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
            false,
            false,
        ));
        ctx.tool_call_updates
            .push(tool_update_optional("terminal-ls-1", None, true, true));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        assert!(
            !expected_tool_completion_statuses_observed(&ctx, &expected_tools, 0),
            "a no-status terminal output update must not satisfy the terminal status contract"
        );

        let err = assert_scenario_tool_execution(&ctx)
            .expect_err("terminal command without Completed status should fail");
        write_test_log(
            "terminal_tool_output_without_status_is_not_completion",
            &format!("{err:#}"),
        );
        assert!(
            err.to_string().contains("to reach Completed"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_terminal_completion_requires_matching_command_and_output() {
        let scenario = run_command_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("terminal.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "terminal-ls-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "ls -la"],
                "parsed_cmd": [{"cmd": "ls -la", "type": "list_files"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "terminal-ls-1",
            None,
            "total 0\n",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
            .expect("matching unified exec output should provide completion evidence");

        write_test_log(
            "codex_unified_exec_terminal_completion_requires_matching_command_and_output",
            &format!("{:?}", ctx.tool_call_updates_for("terminal-ls-1")),
        );
        assert!(
            expected_tool_completion_statuses_observed(&ctx, &expected_tools, 0),
            "matching Codex unified exec output should satisfy the completion contract"
        );
    }

    #[test]
    fn test_codex_unified_exec_terminal_completion_rejects_missing_output() {
        let scenario = run_command_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("terminal.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "terminal-ls-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "ls -la"],
                "parsed_cmd": [{"cmd": "ls -la", "type": "list_files"}],
                "process_id": "1234",
            }),
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("missing command output should not be accepted as completion evidence");
        write_test_log(
            "codex_unified_exec_terminal_completion_rejects_missing_output",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("produced no observable tool output"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_terminal_completion_rejects_terminal_reference_only() {
        let scenario = run_command_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("terminal.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "terminal-ls-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "ls -la"],
                "parsed_cmd": [{"cmd": "ls -la", "type": "list_files"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "terminal-ls-1",
            None,
            "terminal:term-0",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("terminal references alone should not prove command completion");
        write_test_log(
            "codex_unified_exec_terminal_completion_rejects_terminal_reference_only",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("only exposed terminal references"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_terminal_completion_rejects_mismatched_output() {
        let scenario = run_command_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("terminal.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "terminal-ls-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "ls -la"],
                "parsed_cmd": [{"cmd": "ls -la", "type": "list_files"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "terminal-ls-1",
            None,
            "unexpected listing\n",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("wrong command output should not be accepted as completion evidence");
        write_test_log(
            "codex_unified_exec_terminal_completion_rejects_mismatched_output",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("output did not contain expected scenario output"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_requires_matching_path_and_content() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "read-config-1",
            None,
            "{\"key\": \"value\"}",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
            .expect("matching unified exec file read should provide completion evidence");

        write_test_log(
            "codex_unified_exec_read_completion_requires_matching_path_and_content",
            &format!("{:?}", ctx.tool_call_updates_for("read-config-1")),
        );
        assert!(
            expected_tool_completion_statuses_observed(&ctx, &expected_tools, 0),
            "matching Codex unified exec file read should satisfy the completion contract"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_accepts_workspace_and_response_without_output() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        std::fs::write(temp_dir.path().join("config.json"), "{\"key\": \"value\"}")
            .expect("write expected workspace file");
        ctx.agent_message_chunks.push(crate::AgentMessageChunk {
            session_id: "session".to_string(),
            content: "The requested value is value.".to_string(),
            timestamp: std::time::Instant::now(),
        });

        let expected_tools = expected_tool_uses(&ctx.scenario);
        record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0).expect(
            "matching read command, workspace content, and assistant response should provide completion evidence",
        );

        write_test_log(
            "codex_unified_exec_read_completion_accepts_workspace_and_response_without_output",
            &format!("{:?}", ctx.tool_call_updates_for("read-config-1")),
        );
        assert!(
            expected_tool_completion_statuses_observed(&ctx, &expected_tools, 0),
            "Codex read fallback evidence should satisfy the completion contract"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_rejects_workspace_without_response() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        std::fs::write(temp_dir.path().join("config.json"), "{\"key\": \"value\"}")
            .expect("write expected workspace file");

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("workspace content alone must not prove file-read completion");
        write_test_log(
            "codex_unified_exec_read_completion_rejects_workspace_without_response",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("no post-tool assistant response"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_rejects_mismatched_output() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "read-config-1",
            None,
            "{\"key\": \"wrong\"}",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("wrong file content should not be accepted as completion evidence");
        write_test_log(
            "codex_unified_exec_read_completion_rejects_mismatched_output",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("output did not contain expected content"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_rejects_empty_output() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates
            .push(tool_update_optional_content("read-config-1", None, " \n\t"));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("empty read output should not be accepted as completion evidence");
        write_test_log(
            "codex_unified_exec_read_completion_rejects_empty_output",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("produced no observable file content"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_rejects_terminal_reference_only() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "read-config-1",
            None,
            "terminal:term-0",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("terminal references alone should not prove file-read completion");
        write_test_log(
            "codex_unified_exec_read_completion_rejects_terminal_reference_only",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("only exposed terminal references"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_read_completion_rejects_missing_expected_content_source() {
        let scenario = read_file_scenario_without_expected_content();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "read-config-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-lc", "cat \"config.json\""],
                "parsed_cmd": [{"cmd": "cat config.json", "path": "config.json", "type": "read"}],
                "process_id": "1234",
            }),
        ));
        ctx.tool_call_updates.push(tool_update_optional_content(
            "read-config-1",
            None,
            "{\"key\": \"value\"}",
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err("file-read output without an expected source cannot prove completion");
        write_test_log(
            "codex_unified_exec_read_completion_rejects_missing_expected_content_source",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("has no scenario or workspace content to validate against"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn test_codex_unified_exec_write_completion_requires_file_effect() {
        let scenario = write_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("write.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "write-output-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": ["/bin/zsh", "-c", "python3 -c 'from pathlib import Path\npath = Path(\"output.txt\")\npath.write_text(\"Hello, World!\")\n'"],
                "parsed_cmd": [{"cmd": "python3 -c 'from pathlib import Path\npath = Path(\"output.txt\")\npath.write_text(\"Hello, World!\")\n'", "type": "unknown"}],
                "process_id": "1234",
            }),
        ));

        let expected_tools = expected_tool_uses(&ctx.scenario);
        let err =
            record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
                .expect_err(
                    "missing file side effect should not be accepted as completion evidence",
                );
        write_test_log(
            "codex_unified_exec_write_completion_requires_file_effect",
            &format!("{err:#}"),
        );
        let err_chain = format!("{err:#}");
        assert!(
            err_chain.contains("Expected writeFile to create"),
            "unexpected error: {err:#}"
        );

        std::fs::write(temp_dir.path().join("output.txt"), "Hello, World!")
            .expect("write expected file effect");
        record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0)
            .expect("matching file effect should provide completion evidence");
        assert!(
            expected_tool_completion_statuses_observed(&ctx, &expected_tools, 0),
            "matching Codex unified exec file effect should satisfy the completion contract"
        );
    }

    #[test]
    fn test_codex_unified_exec_write_completion_matches_escaped_python_literal() {
        let scenario = fibonacci_write_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("mode_change.yaml").with_working_directory(temp_dir.path());
        let mut ctx = TestContext::new(scenario, config);
        ctx.tool_call_updates.push(tool_update_raw_input(
            "write-fib-1",
            serde_json::json!({
                "source": "unified_exec_startup",
                "command": [
                    "/bin/zsh",
                    "-c",
                    "python3 -c 'from pathlib import Path\n\npath = Path(\"fibonacci.py\")\npath.parent.mkdir(parents=True, exist_ok=True)\npath.write_text(\"def fibonacci(n: int) -> int:\\n    \\\"\\\"\\\"Calculate the nth Fibonacci number.\\\"\\\"\\\"\\n    if n <= 1:\\n        return n\\n    return fibonacci(n - 1) + fibonacci(n - 2)\\n\")\n'",
                ],
                "parsed_cmd": [{"cmd": "python3 -c '...'", "type": "unknown"}],
                "process_id": "1234",
            }),
        ));

        let content = "def fibonacci(n: int) -> int:\n    \"\"\"Calculate the nth Fibonacci number.\"\"\"\n    if n <= 1:\n        return n\n    return fibonacci(n - 1) + fibonacci(n - 2)\n";
        std::fs::write(temp_dir.path().join("fibonacci.py"), content)
            .expect("write expected file effect");

        let expected_tools = expected_tool_uses(&ctx.scenario);
        record_codex_unified_exec_completions_after_end_turn(&mut ctx, &expected_tools, 0).expect(
            "escaped Python literal and exact file effect should provide completion evidence",
        );
        assert!(
            expected_tool_completion_statuses_observed(&ctx, &expected_tools, 0),
            "matching escaped Codex unified exec file write should satisfy the completion contract"
        );
    }

    #[tokio::test]
    async fn test_wait_for_late_terminal_tool_completed_update() {
        let scenario = run_command_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("terminal.yaml").with_working_directory(temp_dir.path());
        let context = Arc::new(Mutex::new(TestContext::new(scenario, config)));
        {
            let mut ctx = context.lock().await;
            ctx.tool_call_updates.push(tool_update_optional(
                "terminal-ls-1",
                Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                false,
                false,
            ));
            ctx.tool_call_updates
                .push(tool_update_optional("terminal-ls-1", None, true, true));
        }

        let expected_tools = {
            let ctx = context.lock().await;
            expected_tool_uses(&ctx.scenario)
        };

        let context_for_update = context.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            context_for_update.lock().await.tool_call_updates.push(tool_update(
                "terminal-ls-1",
                agent_client_protocol_schema::ToolCallStatus::Completed,
            ));
        });

        assert!(
            wait_for_scenario_tool_completion_statuses_with_timeout(
                &context,
                &expected_tools,
                0,
                Duration::from_millis(250),
            )
            .await,
            "late terminal Completed update should be observed before timeout"
        );

        let ctx = context.lock().await;
        assert_scenario_tool_execution_for_expected(&ctx, &expected_tools, 0)
            .expect("late Completed update should satisfy the terminal status contract");
        write_test_log(
            "wait_for_late_terminal_tool_completed_update",
            "waited for delayed terminal ToolCallUpdate status=Completed",
        );
    }

    #[tokio::test]
    async fn test_wait_for_late_read_file_tool_completed_update() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let context = Arc::new(Mutex::new(TestContext::new(scenario, config)));
        {
            let mut ctx = context.lock().await;
            ctx.tool_call_updates.push(tool_update_optional(
                "read-config-1",
                Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                false,
                false,
            ));
            ctx.tool_call_updates
                .push(tool_update_optional("read-config-1", None, false, false));
        }

        let expected_tools = {
            let ctx = context.lock().await;
            expected_tool_uses(&ctx.scenario)
        };

        let context_for_update = context.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            context_for_update.lock().await.tool_call_updates.push(tool_update(
                "read-config-1",
                agent_client_protocol_schema::ToolCallStatus::Completed,
            ));
        });

        assert!(
            wait_for_scenario_tool_completion_statuses_with_timeout(
                &context,
                &expected_tools,
                0,
                Duration::from_millis(250),
            )
            .await,
            "late readFile Completed update should be observed before timeout"
        );

        let ctx = context.lock().await;
        assert_scenario_tool_execution_for_expected(&ctx, &expected_tools, 0)
            .expect("late readFile Completed update should satisfy the tool status contract");
        write_test_log(
            "wait_for_late_read_file_tool_completed_update",
            "waited for delayed readFile ToolCallUpdate status=Completed",
        );
    }

    #[tokio::test]
    async fn test_wait_for_read_file_tool_completion_times_out_without_completed_update() {
        let scenario = read_file_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let config = TestConfig::new("read.yaml").with_working_directory(temp_dir.path());
        let context = Arc::new(Mutex::new(TestContext::new(scenario, config)));
        {
            let mut ctx = context.lock().await;
            ctx.tool_call_updates.push(tool_update_optional(
                "read-config-1",
                Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
                false,
                false,
            ));
            ctx.tool_call_updates
                .push(tool_update_optional("read-config-1", None, false, false));
        }

        let expected_tools = {
            let ctx = context.lock().await;
            expected_tool_uses(&ctx.scenario)
        };

        assert!(
            !wait_for_scenario_tool_completion_statuses_with_timeout(
                &context,
                &expected_tools,
                0,
                Duration::from_millis(80),
            )
            .await,
            "missing readFile Completed update should time out"
        );

        let ctx = context.lock().await;
        let err = assert_scenario_tool_execution_for_expected(&ctx, &expected_tools, 0)
            .expect_err("readFile command without Completed status should fail");
        write_test_log(
            "wait_for_read_file_tool_completion_times_out_without_completed_update",
            &format!("{err:#}"),
        );
        assert!(
            err.to_string().contains("to reach Completed"),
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
    fn test_scenario_tool_execution_rejects_file_effect_without_completed_update() {
        let scenario = edit_scenario();
        let temp_dir = tempfile::TempDir::new().expect("create temp dir");
        let file_path = temp_dir.path().join("hello.py");
        std::fs::write(&file_path, "print(\"Hello, Agent!\")").expect("write fixture");
        let config = TestConfig::new("edit.yaml").with_working_directory(temp_dir.path());
        let ctx = TestContext::new(scenario, config);

        let err = assert_scenario_tool_execution(&ctx)
            .expect_err("file side effect without Completed status should fail");
        write_test_log(
            "scenario_tool_execution_rejects_file_effect_without_completed_update",
            &format!("{err:#}"),
        );
        assert!(
            err.to_string().contains("no ACP tool call updates"),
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
    fn test_scenario_requires_writable_workspace_for_successful_run_commands_any_turn() {
        let scenario: Scenario = serde_yaml::from_str(
            r#"
name: run_command_second_turn_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "first"
  - agentToolUse:
      toolName: readFile
      toolCallId: first-read
      args:
        path: "config.json"
      status: ok
  - userInputs:
      - relativeTime: 1000
        input: "second"
  - agentPermissionRequest:
      sessionId: "session"
      title: "Run command"
      message: "Allow command?"
      options:
        - id: allow_once
          label: "Allow Once"
          kind: allow_once
      decision:
        outcome: selected
        optionId: allow_once
  - agentToolUse:
      toolName: runCmd
      toolCallId: second-run
      args:
        command: "mkdir -p temp && find temp -maxdepth 1 -type f -delete"
      status: ok
"#,
        )
        .expect("parse scenario");

        write_test_log(
            "scenario_requires_writable_workspace_for_successful_run_commands_any_turn",
            "successful runCmd after a later user turn should require writable mode",
        );
        assert!(scenario_requires_writable_workspace(&scenario));

        let mut failing_command = scenario;
        if let TimelineEvent::AgentToolUse { agent_tool_use, .. } =
            &mut failing_command.timeline[4].event
        {
            agent_tool_use.status = Some("failed".to_string());
        }
        assert!(!scenario_requires_writable_workspace(&failing_command));
    }

    #[test]
    fn test_workspace_writable_tool_classifier_normalizes_common_variants() {
        write_test_log(
            "workspace_writable_tool_classifier_normalizes_common_variants",
            "classifier should identify write-capable and execution-capable tool names",
        );

        for tool_name in [
            "writeFile",
            "write_file",
            "Edit",
            "developer__write_file",
            "runCmd",
            "run_cmd",
            "Bash",
            "shell",
            "developer__shell",
        ] {
            assert!(
                tool_can_write_or_execute_in_workspace(tool_name),
                "{tool_name} should require writable mode"
            );
        }

        for tool_name in [
            "readFile",
            "read_file",
            "Read",
            "grep",
            "Glob",
            "listDir",
            "developer__read_file",
        ] {
            assert!(
                !tool_can_write_or_execute_in_workspace(tool_name),
                "{tool_name} should not require writable mode"
            );
        }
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

    #[test]
    fn test_scenario_turns_extract_all_user_turns() {
        let scenario: Scenario = serde_yaml::from_str(
            r#"
name: multi_turn_contract
timeline:
  - sessionStart:
      sessionId: "session"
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
        expectedResponse:
          stopReason: cancelled
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "working"
  - userCancelSession: true
"#,
        )
        .expect("parse scenario");

        let turns = scenario_turns(&scenario);
        write_test_log(
            "scenario_turns_extract_all_user_turns",
            &format!("{turns:?}"),
        );
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].prompt, "first");
        assert!(!turns[0].cancel_session);
        assert_eq!(turns[1].prompt, "second");
        assert_eq!(
            turns[1].expected_stop_reason,
            Some(acp::StopReason::Cancelled)
        );
        assert!(turns[1].cancel_session);
    }

    #[test]
    fn test_scenario_timeout_budget_bounds_single_turn_matrix_cells() {
        let timeout = scenario_test_timeout_for_turn_count(1);
        write_test_log(
            "scenario_timeout_budget_bounds_single_turn_matrix_cells",
            &format!("{timeout:?}"),
        );
        assert_eq!(timeout, Duration::from_secs(150));
        assert!(
            timeout < Duration::from_secs(240),
            "single-turn matrix cells must fail before the outer nextest timeout"
        );
    }

    #[test]
    fn opencode_scenario_timeout_adds_initialize_headroom() {
        let scenario: Scenario = serde_yaml::from_str(
            r#"
name: simple
timeline:
  - userInputs:
      - relativeTime: 0
        input: "hello"
        expectedResponse:
          sessionId: "simple"
          stopReason: end_turn
  - sessionStart:
      sessionId: "simple"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "hi"
"#,
        )
        .expect("parse scenario");
        let opencode_timeout = agent_scenario_timeout(AgentType::OpenCode, &scenario);
        let codex_timeout = agent_scenario_timeout(AgentType::Codex, &scenario);
        write_test_log(
            "opencode_scenario_timeout_adds_initialize_headroom",
            &format!("opencode={opencode_timeout:?}, codex={codex_timeout:?}"),
        );

        assert_eq!(codex_timeout, SINGLE_TURN_SCENARIO_TIMEOUT);
        assert_eq!(
            opencode_timeout,
            SINGLE_TURN_SCENARIO_TIMEOUT + OPENCODE_INITIALIZE_TIMEOUT - DEFAULT_INITIALIZE_TIMEOUT
                + OPENCODE_SESSION_CREATION_TIMEOUT
                - DEFAULT_SESSION_CREATION_TIMEOUT
        );
        assert!(
            opencode_timeout >= Duration::from_secs(360),
            "OpenCode's total scenario budget must include both initialize and \
             session-creation headroom because full-suite startup pressure can \
             consume either phase"
        );
    }

    #[test]
    fn test_scenario_timeout_budget_scales_for_multi_turn_scenarios() {
        let timeout = scenario_test_timeout_for_turn_count(3);
        write_test_log(
            "scenario_timeout_budget_scales_for_multi_turn_scenarios",
            &format!("{timeout:?}"),
        );
        assert_eq!(timeout, Duration::from_secs(410));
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

    fn read_file_scenario() -> Scenario {
        serde_yaml::from_str(
            r#"
name: read_file_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "read config"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: readFile
      toolCallId: read-config-1
      args:
        file_path: "config.json"
      result: '{"key": "value"}'
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse read file scenario")
    }

    fn read_file_scenario_without_expected_content() -> Scenario {
        serde_yaml::from_str(
            r#"
name: read_file_without_expected_content_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "read config"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: readFile
      toolCallId: read-config-1
      args:
        file_path: "config.json"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse read file scenario without expected content")
    }

    fn run_command_scenario() -> Scenario {
        serde_yaml::from_str(
            r#"
name: terminal_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "list files"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: runCmd
      toolCallId: terminal-ls-1
      args:
        command: "ls -la"
      toolExecution:
        startTimeMs: 0
        events:
          - type: stdout
            timeMs: 100
            content: |
              total 0
          - type: completion
            timeMs: 200
            exitCode: 0
      result: |
        total 0
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse terminal scenario")
    }

    fn write_file_scenario() -> Scenario {
        serde_yaml::from_str(
            r#"
name: write_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "write hello"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: writeFile
      toolCallId: write-output-1
      args:
        file_path: "output.txt"
        content: "Hello, World!"
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse write scenario")
    }

    fn fibonacci_write_file_scenario() -> Scenario {
        serde_yaml::from_str(
            r#"
name: mode_change_write_contract
timeline:
  - userInputs:
      - relativeTime: 0
        input: "write fibonacci"
        expectedResponse:
          stopReason: end_turn
  - agentToolUse:
      toolName: writeFile
      toolCallId: write-fib-1
      args:
        file_path: "fibonacci.py"
        content: |
          def fibonacci(n: int) -> int:
              """Calculate the nth Fibonacci number."""
              if n <= 1:
                  return n
              return fibonacci(n - 1) + fibonacci(n - 2)
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "done"
"#,
        )
        .expect("parse fibonacci write scenario")
    }

    fn tool_update(
        id: &str,
        status: agent_client_protocol_schema::ToolCallStatus,
    ) -> crate::ToolCallUpdateRecord {
        tool_update_optional(id, Some(status), false, false)
    }

    fn tool_update_optional(
        id: &str,
        status: Option<agent_client_protocol_schema::ToolCallStatus>,
        has_content: bool,
        has_raw_output: bool,
    ) -> crate::ToolCallUpdateRecord {
        let content_text = has_content.then(|| "tool output".to_string());
        tool_update_optional_with_content(id, status, has_raw_output, content_text)
    }

    fn tool_update_optional_content(
        id: &str,
        status: Option<agent_client_protocol_schema::ToolCallStatus>,
        content: &str,
    ) -> crate::ToolCallUpdateRecord {
        tool_update_optional_with_content(id, status, false, Some(content.to_string()))
    }

    fn tool_update_optional_with_content(
        id: &str,
        status: Option<agent_client_protocol_schema::ToolCallStatus>,
        has_raw_output: bool,
        content_text: Option<String>,
    ) -> crate::ToolCallUpdateRecord {
        crate::ToolCallUpdateRecord {
            session_id: "session".to_string(),
            tool_call_id: id.to_string(),
            status,
            title: Some("editFile".to_string()),
            kind: None,
            has_content: content_text.is_some(),
            has_locations: false,
            has_raw_input: false,
            has_raw_output,
            raw_input: None,
            raw_output: None,
            content_text,
            timestamp: std::time::Instant::now(),
        }
    }

    fn tool_update_raw_input(
        id: &str,
        raw_input: serde_json::Value,
    ) -> crate::ToolCallUpdateRecord {
        crate::ToolCallUpdateRecord {
            session_id: "session".to_string(),
            tool_call_id: id.to_string(),
            status: Some(agent_client_protocol_schema::ToolCallStatus::InProgress),
            title: Some("unified exec".to_string()),
            kind: None,
            has_content: false,
            has_locations: false,
            has_raw_input: true,
            has_raw_output: false,
            raw_input: Some(raw_input),
            raw_output: None,
            content_text: None,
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
