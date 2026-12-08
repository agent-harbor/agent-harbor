// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Client Resume E2E Tests
//!
//! Verifies that session events recorded from one agent (Claude Code) can be
//! converted into another agent's native session format (Codex rollout JSONL)
//! and produce structurally valid output.
//!
//! This is the core cross-client portability promise: an AHR recording made
//! with one agent can be used to resume in a different agent.
//!
//! # Test Flow
//!
//! 1. **Record phase**: Run mock-agent through `claude_code_all_events.yaml`
//!    via the REST server. Collect SSE events. Retrieve the AHR file.
//!
//! 2. **Convert**: Read AHR events, convert them to Codex rollout JSONL
//!    entries using a direct conversion (analogous to
//!    `ahr_events_to_claude_session_entries` but targeting Codex format).
//!
//! 3. **Verify structural validity**: Parse the generated Codex session file
//!    and verify it has the expected entries (session_meta header, messages,
//!    tool calls mapped to Codex format).
//!
//! # Skip Conditions
//!
//! - Skips if `mock-agent` binary is not found.

use ah_agents::codex_session::{
    CodexContentBlock, CodexFunctionCallPayload, CodexGitState, CodexLocalShellCallPayload,
    CodexMessagePayload, CodexMeta, CodexRolloutItem, CodexRolloutLine, CodexSessionMetaPayload,
    CodexShellAction,
};
use ah_agents::grok_session::{GrokSessionWriter, validate_grok_session_structure};
use ah_agents::session_writer_registry::has_production_session_writer;
use ah_core::{
    AgentSessionWriter, AgentType as CoreAgentType, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionMetadata, ToolResult as AhToolResult,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    AcpLaunchCommand, AgentChoice, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent as ApiSessionEvent, SessionStatus, SessionToolStatus,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use anyhow::{Context, Result};
use chrono::Utc;
use futures::StreamExt;
use llm_api_proxy::scenario::tool_profiles::ToolProfiles;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Locate the mock-agent binary.
fn find_mock_agent_binary() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent()?.parent()?.parent()?;
    let debug_bin = repo_root.join("target/debug/mock-agent");
    if debug_bin.exists() {
        return Some(debug_bin);
    }
    which::which("mock-agent").ok()
}

/// Scenario files for the capture phase.
fn session_format_scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/session_format")
}

/// Initialise a minimal git repo.
fn init_git_repo(dir: &Path) -> Result<()> {
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir)
        .reliable_output()
        .context("git init failed")?;
    std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "--allow-empty",
            "-m",
            "init",
        ])
        .current_dir(dir)
        .reliable_output()
        .context("git commit failed")?;
    Ok(())
}

/// A handle owning a running REST server.
struct TestServerHandle {
    addr: SocketAddr,
    abort_handles: Vec<tokio::task::AbortHandle>,
}

impl TestServerHandle {
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for TestServerHandle {
    fn drop(&mut self) {
        for h in &self.abort_handles {
            h.abort();
        }
    }
}

/// Start a REST server with recordings_dir configured.
async fn start_test_server(db_path: &Path, recordings_dir: &Path) -> Result<TestServerHandle> {
    std::fs::create_dir_all(recordings_dir).ok();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound = server.bind().await.context("Failed to bind server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound.serve().await {
            tracing::warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok(TestServerHandle {
        addr,
        abort_handles: bg_abort_handles,
    })
}

/// Collect SSE events until the session reaches a terminal status.
async fn collect_events_until_complete(
    client: &RestClient,
    session_id: &str,
    timeout: Duration,
) -> Result<Vec<serde_json::Value>> {
    let mut stream = client
        .stream_session_events(session_id)
        .await
        .context("Failed to open SSE stream")?;

    let mut events: Vec<serde_json::Value> = Vec::new();
    let grace = Duration::from_millis(500);
    let mut terminal_seen = false;

    loop {
        let current_timeout = if terminal_seen { grace } else { timeout };
        match tokio::time::timeout(current_timeout, stream.next()).await {
            Ok(Some(Ok(api_event))) => {
                let value = serde_json::to_value(&api_event)?;
                let is_terminal = matches!(
                    &api_event,
                    ApiSessionEvent::Status(s) if matches!(
                        s.status,
                        SessionStatus::Completed
                            | SessionStatus::Failed
                            | SessionStatus::Cancelled
                    )
                );
                events.push(value);
                if is_terminal {
                    tracing::info!("Terminal status seen after {} events", events.len());
                    terminal_seen = true;
                }
            }
            Ok(Some(Err(e))) => {
                tracing::warn!("SSE error: {}", e);
                break;
            }
            Ok(None) => {
                tracing::info!("SSE stream closed after {} events", events.len());
                break;
            }
            Err(_) => {
                if !terminal_seen {
                    tracing::warn!("Timeout waiting for events ({:?})", timeout);
                }
                break;
            }
        }
    }

    Ok(events)
}

// ---------------------------------------------------------------------------
// AHR -> Codex rollout JSONL conversion
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into Codex rollout JSONL lines.
///
/// This is the Codex equivalent of `ahr_events_to_claude_session_entries` from
/// the Claude Code resume test. It translates AHR events into the Codex rollout
/// format:
///
/// - `UserInput` -> `message` with role "user"
/// - `Thought`   -> `message` with role "assistant" (thinking content block)
/// - `ToolUse`   -> `local_shell_call` (if tool is Bash/bash) or `function_call`
/// - `ToolResult` -> updates the corresponding tool call's output/status
///
/// Status, Log, FileEdit, FileRead, Diff, Plan, etc. are skipped.
fn ahr_events_to_codex_rollout_lines(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> Vec<CodexRolloutLine> {
    let now = Utc::now();
    let timestamp_str = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let mut lines = Vec::new();

    // First line: session_meta header
    lines.push(CodexRolloutLine {
        timestamp: timestamp_str.clone(),
        item: CodexRolloutItem::SessionMeta {
            payload: CodexSessionMetaPayload {
                meta: CodexMeta {
                    id: session_id.to_string(),
                    timestamp: timestamp_str.clone(),
                    cwd: cwd.to_string(),
                    originator: "codex-cli".to_string(),
                    cli_version: "0.1.0".to_string(),
                    source: Some("cli".to_string()),
                    instructions: None,
                },
                git: Some(CodexGitState {
                    commit_hash: None,
                    branch: Some("main".to_string()),
                    repository_url: None,
                }),
            },
        },
    });

    // Track tool_execution_id -> call_id mapping for pairing ToolUse with
    // ToolResult. We emit the tool call line immediately and store the index
    // so we can update the output/status when the ToolResult arrives.
    let mut exec_id_to_line_idx: HashMap<String, usize> = HashMap::new();

    for event in events {
        let ts = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                lines.push(CodexRolloutLine {
                    timestamp: ts,
                    item: CodexRolloutItem::Message {
                        payload: CodexMessagePayload {
                            role: "user".to_string(),
                            content: vec![CodexContentBlock::Text { text: content }],
                        },
                    },
                });
            }

            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                lines.push(CodexRolloutLine {
                    timestamp: ts,
                    item: CodexRolloutItem::Message {
                        payload: CodexMessagePayload {
                            role: "assistant".to_string(),
                            content: vec![CodexContentBlock::Thinking { thinking: content }],
                        },
                    },
                });
            }

            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let tool_args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));

                let call_id = format!(
                    "call_{}",
                    &Uuid::new_v4().to_string().replace('-', "")[..24]
                );
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();

                let is_bash = tool_name.eq_ignore_ascii_case("bash");

                let line = if is_bash {
                    // Extract command from args
                    let command = tool_args
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&tool_args_str)
                        .to_string();
                    let tool_cwd =
                        tool_args.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());

                    CodexRolloutLine {
                        timestamp: ts,
                        item: CodexRolloutItem::LocalShellCall {
                            payload: CodexLocalShellCallPayload {
                                call_id: call_id.clone(),
                                status: "in_progress".to_string(),
                                action: CodexShellAction {
                                    command,
                                    cwd: tool_cwd,
                                },
                                output: None,
                            },
                        },
                    }
                } else {
                    CodexRolloutLine {
                        timestamp: ts,
                        item: CodexRolloutItem::FunctionCall {
                            payload: CodexFunctionCallPayload {
                                name: tool_name,
                                arguments: serde_json::to_string(&tool_args).unwrap_or_default(),
                                call_id: call_id.clone(),
                            },
                        },
                    }
                };

                let idx = lines.len();
                lines.push(line);
                exec_id_to_line_idx.insert(exec_id, idx);
            }

            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let result_content = String::from_utf8_lossy(&tr.tool_output).to_string();
                let is_error = matches!(tr.status, ah_rest_api_contract::SessionToolStatus::Failed);

                // Update the corresponding tool call line's output/status
                if let Some(&idx) = exec_id_to_line_idx.get(&exec_id) {
                    if let Some(line) = lines.get_mut(idx) {
                        match &mut line.item {
                            CodexRolloutItem::LocalShellCall { payload } => {
                                payload.status = if is_error {
                                    "failed".to_string()
                                } else {
                                    "completed".to_string()
                                };
                                payload.output = Some(result_content);
                            }
                            CodexRolloutItem::FunctionCall { .. } => {
                                // FunctionCall in Codex format does not have an
                                // output field. The result would normally appear
                                // as a subsequent message. For structural validity
                                // we skip updating it.
                            }
                            _ => {}
                        }
                    }
                }
            }

            // Skip non-conversation events
            _ => {}
        }
    }

    lines
}

/// Serialize Codex rollout lines to JSONL string.
fn codex_lines_to_jsonl(lines: &[CodexRolloutLine]) -> Result<String> {
    let mut content = String::new();
    for line in lines {
        let json = serde_json::to_string(line)?;
        content.push_str(&json);
        content.push('\n');
    }
    Ok(content)
}

// ---------------------------------------------------------------------------
// AHR -> Grok chat_history.jsonl conversion
// ---------------------------------------------------------------------------

const GROK_CROSS_CLIENT_MARKERS: &[&str] = &[
    "project.toml",
    "src/utils.rs",
    "tests/test_utils.rs",
    "format_greeting",
    "wrap_error",
];

fn ahr_events_to_grok_timeline(
    events: &[ApiSessionEvent],
    session_id: &str,
    project_dir: &Path,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(session_id.to_string(), project_dir.to_path_buf())
        .with_model("grok-composer-2.5-fast")
        .with_provider("xai");
    let mut timeline = ObservedEventTimeline::new(CoreAgentType::Grok, metadata);
    let mut pending_tools: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut event_index = 0usize;

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                push_grok_observed_event(
                    &mut timeline,
                    &mut event_index,
                    ObservedEventKind::UserMessage { content },
                    project_dir,
                );
            }
            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                push_grok_observed_event(
                    &mut timeline,
                    &mut event_index,
                    ObservedEventKind::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    project_dir,
                );
            }
            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args = String::from_utf8_lossy(&tu.tool_args).to_string();
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                pending_tools.insert(
                    exec_id,
                    grok_tool_call_from_ahr(&tool_name, &tool_args, project_dir),
                );
            }
            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let (tool_name, args) = pending_tools.remove(&exec_id).unwrap_or_else(|| {
                    let fallback_name = String::from_utf8_lossy(&tr.tool_name).to_string();
                    grok_tool_call_from_ahr(&fallback_name, "{}", project_dir)
                });
                let result_content = grok_tool_result_content(&tr.tool_output);
                let is_error = matches!(tr.status, SessionToolStatus::Failed);
                push_grok_observed_event(
                    &mut timeline,
                    &mut event_index,
                    ObservedEventKind::ToolExecution {
                        tool_name,
                        args,
                        result: AhToolResult {
                            content: result_content,
                            is_error,
                            no_result: false,
                        },
                        duration_ms: 0,
                    },
                    project_dir,
                );
            }
            _ => {}
        }
    }

    for (_exec_id, (tool_name, args)) in pending_tools {
        push_grok_observed_event(
            &mut timeline,
            &mut event_index,
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result: AhToolResult::error("Tool execution was interrupted before AHR result"),
                duration_ms: 0,
            },
            project_dir,
        );
    }

    timeline
}

fn push_grok_observed_event(
    timeline: &mut ObservedEventTimeline,
    event_index: &mut usize,
    kind: ObservedEventKind,
    project_dir: &Path,
) {
    let event = ObservedEvent::new(format!("grok-cross-client-{event_index}"), kind, 0)
        .with_cwd(project_dir.to_path_buf());
    timeline.push_event(event);
    *event_index += 1;
}

fn grok_tool_result_content(tool_output: &[u8]) -> String {
    let content = String::from_utf8_lossy(tool_output).to_string();
    if content.is_empty() {
        "Tool completed without output".to_string()
    } else {
        content
    }
}

fn grok_tool_call_from_ahr(
    tool_name: &str,
    tool_args_str: &str,
    project_dir: &Path,
) -> (String, serde_json::Value) {
    let parsed_args = serde_json::from_str(tool_args_str).unwrap_or_else(|_| serde_json::json!({}));
    let scenario_args = json_object_to_yaml_args(&parsed_args);
    let tool_profiles = ToolProfiles::with_workspace_root(project_dir);

    if let Some(mapped) =
        tool_profiles.map_tool_call(AgentSoftware::Grok, tool_name, &scenario_args)
    {
        let args = serde_json::to_value(mapped.args).unwrap_or_else(|_| serde_json::json!({}));
        if !mapped.name.trim().is_empty() {
            return (mapped.name, args);
        }
    }

    grok_fallback_tool_call(tool_name, parsed_args)
}

fn grok_fallback_tool_call(
    tool_name: &str,
    parsed_args: serde_json::Value,
) -> (String, serde_json::Value) {
    let trimmed_name = tool_name.trim();

    if trimmed_name.eq_ignore_ascii_case("task") {
        return (
            "spawn_subagent".to_string(),
            serde_json::json!({
                "description": parsed_args
                    .get("description")
                    .and_then(|value| value.as_str())
                    .unwrap_or("AHR sub-agent task"),
                "prompt": parsed_args
                    .get("prompt")
                    .and_then(|value| value.as_str())
                    .unwrap_or("Continue the recorded sub-agent task from AHR history"),
            }),
        );
    }

    if trimmed_name.is_empty() {
        return (
            "use_tool".to_string(),
            serde_json::json!({
                "tool_name": "unknown_ahr_tool",
                "arguments": parsed_args,
            }),
        );
    }

    (trimmed_name.to_string(), parsed_args)
}

fn json_object_to_yaml_args(value: &serde_json::Value) -> HashMap<String, serde_yaml::Value> {
    value
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| {
                    serde_yaml::to_value(value).ok().map(|yaml| (key.clone(), yaml))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn grok_session_jsonl_from_ahr(
    events: &[ApiSessionEvent],
    session_id: &str,
    project_dir: &Path,
) -> Result<Vec<u8>> {
    let timeline = ahr_events_to_grok_timeline(events, session_id, project_dir);
    let writer = GrokSessionWriter::new();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .context("failed to generate Grok chat_history.jsonl from AHR events")?;
    let entries = GrokSessionWriter::parse_jsonl(&content.bytes)
        .context("generated Grok chat_history.jsonl did not parse")?;
    validate_grok_session_structure(&entries)
        .map_err(|err| anyhow::anyhow!("generated Grok chat_history.jsonl is invalid: {err}"))?;
    Ok(content.bytes)
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Cross-client resume test: record a Claude Code session via AHR, convert
/// the AHR events to Codex rollout JSONL format, and verify the generated
/// session file is structurally valid.
///
/// This verifies the core cross-client portability promise: events recorded
/// from one agent can be converted to another agent's session format.
#[tokio::test(flavor = "multi_thread")]
async fn cross_client_resume_claude_to_codex() -> Result<()> {
    init();
    tracing::info!("Test: cross_client_resume_claude_to_codex");

    let mock_agent_binary = match find_mock_agent_binary() {
        Some(b) => b,
        None => {
            tracing::warn!("SKIP: mock-agent binary not found");
            return Ok(());
        }
    };

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let temp_dir = tempfile::tempdir()?;
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir)?;
    init_git_repo(&workspace_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("capture.sqlite");

    let server = start_test_server(&db_path, &recordings_dir).await?;
    let api_url = server.url();
    tracing::info!("REST server started at {}", api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    let scenario_path = session_format_scenarios_dir().join("claude_code_all_events.yaml");
    if !scenario_path.exists() {
        tracing::warn!(
            "Scenario file not found: {}. Skipping.",
            scenario_path.display()
        );
        return Ok(());
    }

    // Create task with mock-agent
    let launch_cmd = AcpLaunchCommand {
        binary: mock_agent_binary.to_path_buf(),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: Some("Cross-Client Capture Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
        tier: None,
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Test cross-client capture for Claude-to-Codex resume".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace_dir.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: Default::default(),
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };

    let response = client.create_task(&request).await?;
    let session_id = response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned"))?;

    tracing::info!("Task created, session_id = {}", session_id);

    // Collect events until session completes
    let _events =
        collect_events_until_complete(&client, &session_id, Duration::from_secs(60)).await?;

    tracing::info!("SSE collection complete ({} events)", _events.len());

    // Give server time to flush AHR
    tokio::time::sleep(Duration::from_millis(500)).await;

    // ------------------------------------------------------------------ //
    // Phase 2: Read AHR and convert to Codex rollout JSONL
    // ------------------------------------------------------------------ //

    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    assert!(
        events_ahr.exists(),
        "AHR file should exist at {}",
        events_ahr.display()
    );

    let ahr_events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)?;
    tracing::info!("Reconstructed {} events from AHR", ahr_events.len());
    assert!(
        !ahr_events.is_empty(),
        "AHR should contain at least one event"
    );

    // Drop the recording server; we no longer need it
    drop(server);

    let codex_session_id = Uuid::new_v4().to_string();
    let cwd = workspace_dir.to_string_lossy().to_string();

    // Convert AHR events -> Codex rollout lines
    let codex_lines = ahr_events_to_codex_rollout_lines(&ahr_events, &codex_session_id, &cwd);

    tracing::info!(
        "Generated {} Codex rollout lines from {} AHR events",
        codex_lines.len(),
        ahr_events.len()
    );

    // Must have at least the session_meta header + 1 event
    assert!(
        codex_lines.len() >= 2,
        "Should have at least 2 Codex rollout lines (header + event), got {}",
        codex_lines.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Verify structural validity of the Codex session file
    // ------------------------------------------------------------------ //

    // 3a. Write to temp file
    let codex_session_file = temp_dir.path().join("cross-client.rollout.jsonl");
    let jsonl_content = codex_lines_to_jsonl(&codex_lines)?;
    std::fs::write(&codex_session_file, &jsonl_content)?;

    tracing::info!(
        "Wrote Codex session file: {} ({} bytes, {} lines)",
        codex_session_file.display(),
        jsonl_content.len(),
        codex_lines.len()
    );

    // 3b. Parse every line back as CodexRolloutLine
    let written = std::fs::read_to_string(&codex_session_file)?;
    let parsed_lines: Vec<CodexRolloutLine> = written
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str::<CodexRolloutLine>(line).unwrap_or_else(|e| {
                panic!(
                    "Codex rollout line {} is not valid CodexRolloutLine: {}",
                    i + 1,
                    e
                )
            })
        })
        .collect();

    // 3c. First line must be session_meta
    match &parsed_lines[0].item {
        CodexRolloutItem::SessionMeta { payload } => {
            assert_eq!(payload.meta.id, codex_session_id, "Session ID should match");
            assert_eq!(payload.meta.cwd, cwd, "CWD should match");
            assert_eq!(
                payload.meta.originator, "codex-cli",
                "Originator should be 'codex-cli'"
            );
            tracing::info!(
                "session_meta validated: id={}, cwd={}",
                payload.meta.id,
                payload.meta.cwd
            );
        }
        other => panic!("First line should be SessionMeta, got: {:?}", other),
    }

    // 3d. Verify we have at least one non-header entry
    let non_header_count = parsed_lines
        .iter()
        .filter(|l| !matches!(l.item, CodexRolloutItem::SessionMeta { .. }))
        .count();
    assert!(
        non_header_count >= 1,
        "Should have at least 1 non-header Codex rollout entry, got {}",
        non_header_count
    );

    // 3e. Verify each line has required common fields (timestamp, type)
    for (i, line) in written.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("Line {} is not valid JSON: {}", i + 1, e));

        assert!(
            entry["timestamp"].is_string(),
            "Line {} should have timestamp field",
            i + 1
        );
        let ts = entry["timestamp"].as_str().unwrap();
        assert!(
            ts.contains("T") && ts.ends_with("Z"),
            "Line {} timestamp should be ISO 8601: {}",
            i + 1,
            ts
        );

        assert!(
            entry["type"].is_string(),
            "Line {} should have type field",
            i + 1
        );
    }

    // 3f. Verify type distribution: count messages, shell calls, function calls
    let mut type_counts: HashMap<String, usize> = HashMap::new();
    for line in &parsed_lines {
        let type_name = match &line.item {
            CodexRolloutItem::SessionMeta { .. } => "session_meta",
            CodexRolloutItem::ResponseItem { .. } => "response_item",
            CodexRolloutItem::Message { .. } => "message",
            CodexRolloutItem::LocalShellCall { .. } => "local_shell_call",
            CodexRolloutItem::FunctionCall { .. } => "function_call",
            CodexRolloutItem::FunctionCallOutput { .. } => "function_call_output",
            CodexRolloutItem::EventMsg { .. } => "event_msg",
        };
        *type_counts.entry(type_name.to_string()).or_insert(0) += 1;
    }

    tracing::info!("Codex rollout type distribution: {:?}", type_counts);

    // Must have exactly 1 session_meta
    assert_eq!(
        type_counts.get("session_meta"),
        Some(&1),
        "Should have exactly 1 session_meta"
    );

    // Should have at least one message (user input or thinking)
    let message_count = type_counts.get("message").copied().unwrap_or(0);
    assert!(
        message_count >= 1,
        "Should have at least 1 message entry, got {}",
        message_count
    );

    // 3g. Verify message roles are valid
    for line in &parsed_lines {
        if let CodexRolloutItem::Message { payload } = &line.item {
            assert!(
                payload.role == "user" || payload.role == "assistant",
                "Message role should be 'user' or 'assistant', got '{}'",
                payload.role
            );
            assert!(
                !payload.content.is_empty(),
                "Message content should not be empty"
            );
        }
    }

    // 3h. Verify local_shell_call entries have valid structure
    for line in &parsed_lines {
        if let CodexRolloutItem::LocalShellCall { payload } = &line.item {
            assert!(
                payload.call_id.starts_with("call_"),
                "call_id should start with 'call_', got: {}",
                payload.call_id
            );
            assert!(
                !payload.action.command.is_empty(),
                "Shell command should not be empty"
            );
            assert!(
                ["in_progress", "completed", "failed"].contains(&payload.status.as_str()),
                "Status should be valid, got: {}",
                payload.status
            );
        }
    }

    // 3i. Verify function_call entries have valid structure
    for line in &parsed_lines {
        if let CodexRolloutItem::FunctionCall { payload } = &line.item {
            assert!(
                payload.call_id.starts_with("call_"),
                "call_id should start with 'call_', got: {}",
                payload.call_id
            );
            assert!(
                !payload.name.is_empty(),
                "Function name should not be empty"
            );
            // Arguments should be valid JSON
            let _args: serde_json::Value =
                serde_json::from_str(&payload.arguments).unwrap_or_else(|e| {
                    panic!(
                        "FunctionCall arguments should be valid JSON: {} (args: {})",
                        e, payload.arguments
                    )
                });
        }
    }

    // 3j. Verify JSONL round-trip: re-serialize and re-parse
    for (i, line) in parsed_lines.iter().enumerate() {
        let re_serialized = serde_json::to_string(line)
            .unwrap_or_else(|e| panic!("Failed to re-serialize line {}: {}", i, e));
        let _re_parsed: CodexRolloutLine = serde_json::from_str(&re_serialized)
            .unwrap_or_else(|e| panic!("Failed to re-parse line {}: {}", i, e));
    }

    // 3k. Both agents resume a session Agent Harbor wrote, per the recovery
    // capability registry (native resume recipe plus AHR import), and each
    // has a registered production session writer.
    for (software, agent_type) in [
        (AgentSoftware::Claude, CoreAgentType::ClaudeCode),
        (AgentSoftware::Codex, CoreAgentType::Codex),
    ] {
        assert!(
            ah_recovery_capability::registry().seeded_resume(software).is_ok(),
            "the registry must resume {software:?} from a session Agent Harbor writes"
        );
        assert!(
            has_production_session_writer(&agent_type),
            "{software:?} must have a production session writer"
        );
    }

    tracing::info!(
        "Cross-client resume test PASSED: {} AHR events -> {} Codex rollout lines \
         (types: {:?})",
        ahr_events.len(),
        codex_lines.len(),
        type_counts
    );

    Ok(())
}

/// Cross-client resume test: record a Claude Code-style AHR session with the
/// mock ACP agent, convert the AHR events to Grok Build `chat_history.jsonl`,
/// and verify the generated native file is structurally valid.
///
/// M10 added the ACP resume launcher path for Grok, which resumes by UUID from
/// `$GROK_HOME/sessions/<encoded-cwd>/<uuid>/chat_history.jsonl`. This test
/// guards the cross-client input side of that path.
#[tokio::test(flavor = "multi_thread")]
async fn cross_client_resume_claude_to_grok() -> Result<()> {
    init();
    tracing::info!("Test: cross_client_resume_claude_to_grok");

    let mock_agent_binary = find_mock_agent_binary()
        .context("mock-agent binary must be built for cross-client Grok resume coverage")?;

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let temp_dir = tempfile::tempdir()?;
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir)?;
    init_git_repo(&workspace_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("capture-grok.sqlite");

    let server = start_test_server(&db_path, &recordings_dir).await?;
    let api_url = server.url();
    tracing::info!("REST server started at {}", api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    let scenario_path = session_format_scenarios_dir().join("claude_code_all_events.yaml");
    assert!(
        scenario_path.exists(),
        "Scenario file not found: {}",
        scenario_path.display()
    );

    let launch_cmd = AcpLaunchCommand {
        binary: mock_agent_binary.to_path_buf(),
        args: vec![
            "--disable-follower".to_string(),
            "--scenario".to_string(),
            scenario_path.to_string_lossy().to_string(),
        ],
    };

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Acp,
            version: "test".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: Some("Cross-Client Grok Capture Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
        tier: None,
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Test cross-client capture for Claude-to-Grok resume".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace_dir.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: Default::default(),
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };

    let response = client.create_task(&request).await?;
    let session_id = response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned"))?;

    tracing::info!("Task created, session_id = {}", session_id);

    let _events =
        collect_events_until_complete(&client, &session_id, Duration::from_secs(60)).await?;
    tracing::info!("SSE collection complete ({} events)", _events.len());

    tokio::time::sleep(Duration::from_millis(500)).await;

    // ------------------------------------------------------------------ //
    // Phase 2: Read AHR and convert to Grok chat_history.jsonl
    // ------------------------------------------------------------------ //

    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    assert!(
        events_ahr.exists(),
        "AHR file should exist at {}",
        events_ahr.display()
    );

    let ahr_events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)?;
    tracing::info!("Reconstructed {} events from AHR", ahr_events.len());
    assert!(
        !ahr_events.is_empty(),
        "AHR should contain at least one event"
    );

    drop(server);

    let grok_session_id = Uuid::new_v4().to_string();
    let chat_history = grok_session_jsonl_from_ahr(&ahr_events, &grok_session_id, &workspace_dir)?;
    let chat_history_path = temp_dir.path().join("cross-client-chat_history.jsonl");
    std::fs::write(&chat_history_path, &chat_history)?;

    tracing::info!(
        "Wrote Grok chat history: {} ({} bytes)",
        chat_history_path.display(),
        chat_history.len()
    );

    let text = String::from_utf8_lossy(&chat_history);
    let missing_markers = GROK_CROSS_CLIENT_MARKERS
        .iter()
        .copied()
        .filter(|marker| !text.contains(marker))
        .collect::<Vec<_>>();
    assert!(
        missing_markers.is_empty(),
        "Grok cross-client chat_history omitted AHR markers: {missing_markers:?}"
    );

    let entries = GrokSessionWriter::parse_jsonl(&chat_history)?;
    validate_grok_session_structure(&entries)
        .map_err(|err| anyhow::anyhow!("Grok cross-client chat_history invalid: {err}"))?;

    let user_entries = entries.iter().filter(|entry| entry.entry_type == "user").count();
    let assistant_entries = entries.iter().filter(|entry| entry.entry_type == "assistant").count();
    let tool_calls = entries
        .iter()
        .filter_map(|entry| entry.tool_calls.as_ref())
        .flat_map(|calls| calls.iter())
        .collect::<Vec<_>>();
    let tool_results = entries.iter().filter(|entry| entry.entry_type == "tool_result").count();

    assert!(
        user_entries > 0,
        "Grok cross-client chat_history must contain user entries"
    );
    assert!(
        assistant_entries > 0,
        "Grok cross-client chat_history must contain assistant entries"
    );
    assert!(
        !tool_calls.is_empty(),
        "Grok cross-client chat_history must contain tool calls"
    );
    assert_eq!(
        tool_calls.len(),
        tool_results,
        "Grok cross-client chat_history must pair every tool call with a tool_result"
    );
    assert!(
        tool_calls.iter().any(|call| call.name == "write"),
        "Grok cross-client chat_history should contain native write tool calls: {tool_calls:#?}"
    );

    assert!(
        ah_recovery_capability::registry().seeded_resume(AgentSoftware::Grok).is_ok(),
        "the registry must resume Grok from a session Agent Harbor writes (M10)"
    );
    assert!(
        has_production_session_writer(&CoreAgentType::Grok),
        "Grok must have a production session writer (M10)"
    );

    tracing::info!(
        "Cross-client Grok resume test PASSED: {} AHR events -> {} chat_history bytes",
        ahr_events.len(),
        chat_history.len(),
    );

    Ok(())
}
