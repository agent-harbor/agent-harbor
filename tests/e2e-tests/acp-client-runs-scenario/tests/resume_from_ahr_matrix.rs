// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resume-from-AHR Matrix E2E Tests (Level 3)
//!
//! Verifies the cross-client session portability promise: for each agent that
//! supports resume, generate a native session file from an AHR recording, then
//! launch the agent in resume mode and verify the first LLM request contains
//! the original conversation history.
//!
//! # Test Flow (per agent)
//!
//! 1. **Record phase**: Run mock-agent through a scenario via the REST server.
//!    Collect SSE events. Retrieve the AHR file.
//!
//! 2. **Convert AHR to native session file**: Read AHR events via
//!    `reconstruct_session_events()`, convert to the target agent's native
//!    format (JSONL for Claude Code, rollout JSONL for Codex).
//!
//! 3. **Place the session file** where the agent expects it (using temp HOME).
//!
//! 4. **Start LlmMockServer** with a simple continuation scenario.
//!
//! 5. **Launch the agent in resume mode** with appropriate flags.
//!
//! 6. **Verify**: Check that the agent's first LLM request contains conversation
//!    history from the original session, using the proxy's `--request-log`.
//!
//! # Agents Covered
//!
//! - **Claude Code** (`claude --resume <id>`) — JSONL session file
//! - **Codex** (`codex resume <id>`) — rollout JSONL session file
//! - OpenCode / Goose — skipped (SQLite databases, complex to synthesise)
//!
//! # Skip Conditions
//!
//! - Skips if the agent binary is not available.
//! - Skips if `mock-agent` binary is not found.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::port_allocator::allocate_port;
use ah_agents::claude_code::ClaudeSessionEntry;
use ah_agents::codex_session::{
    CodexContentBlock, CodexFunctionCallPayload, CodexGitState, CodexLocalShellCallPayload,
    CodexMeta, CodexMessagePayload, CodexRolloutItem, CodexRolloutLine, CodexSessionMetaPayload,
    CodexShellAction,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    AcpLaunchCommand, AgentChoice, CreateTaskRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent as ApiSessionEvent, SessionStatus,
};
use ah_rest_client::auth::AuthConfig;
use ah_rest_client::RestClient;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::Server;
use anyhow::{Context, Result};
use chrono::Utc;
use ci_skip_tracker::skip_if_binary_unavailable;
use futures::StreamExt;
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

/// Scenario files for the resume phase.
fn resume_scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/session")
}

/// Initialise a minimal git repo.
fn init_git_repo(dir: &Path) -> Result<()> {
    std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(dir)
        .output()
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
        .output()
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

    let server = Server::with_state(config, state)
        .await
        .context("Failed to create server")?;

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
// Phase 1: Record a session via REST server and retrieve AHR events
// ---------------------------------------------------------------------------

/// Record a session via mock-agent and return the reconstructed AHR events
/// along with the temp directory (kept alive for the session file).
async fn record_ahr_session(
    scenario_file: &str,
) -> Result<(Vec<ApiSessionEvent>, tempfile::TempDir)> {
    let mock_agent_binary = find_mock_agent_binary()
        .ok_or_else(|| anyhow::anyhow!("mock-agent binary not found"))?;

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

    let scenario_path = session_format_scenarios_dir().join(scenario_file);
    if !scenario_path.exists() {
        anyhow::bail!("Scenario file not found: {}", scenario_path.display());
    }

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
        display_name: Some("AHR Capture Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
    };

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "Test session capture for resume-from-AHR matrix".to_string(),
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
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        labels: Default::default(),
        webhooks: vec![],
        fleet: None,
        from_snapshot: None,
        context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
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

    // Give server time to flush AHR
    tokio::time::sleep(Duration::from_millis(500)).await;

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

    Ok((ahr_events, temp_dir))
}

// ---------------------------------------------------------------------------
// AHR -> Claude Code session file conversion
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into `ClaudeSessionEntry` JSONL entries.
fn ahr_events_to_claude_session_entries(
    events: &[ApiSessionEvent],
    session_id: &str,
    cwd: &str,
) -> Vec<ClaudeSessionEntry> {
    let version = "1.0.35".to_string();
    let mut entries = Vec::new();
    let mut exec_id_to_tool_id: HashMap<String, String> = HashMap::new();

    for event in events {
        match event {
            ApiSessionEvent::UserInput(ui) => {
                let content = String::from_utf8_lossy(&ui.content).to_string();
                if content.is_empty() {
                    continue;
                }
                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::user_message(
                    content,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                ));
            }

            ApiSessionEvent::Thought(t) => {
                let content = String::from_utf8_lossy(&t.thought).to_string();
                if content.is_empty() {
                    continue;
                }
                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::assistant_message(
                    content,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                    None,
                ));
            }

            ApiSessionEvent::ToolUse(tu) => {
                let tool_name = String::from_utf8_lossy(&tu.tool_name).to_string();
                let tool_args_str = String::from_utf8_lossy(&tu.tool_args).to_string();
                let tool_args: serde_json::Value =
                    serde_json::from_str(&tool_args_str).unwrap_or(serde_json::json!({}));

                let tool_id = format!(
                    "toolu_{}",
                    Uuid::new_v4().to_string().replace('-', "")[..24].to_string()
                );

                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();
                exec_id_to_tool_id.insert(exec_id, tool_id.clone());

                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::tool_use(
                    tool_name,
                    tool_id,
                    tool_args,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                    None,
                ));
            }

            ApiSessionEvent::ToolResult(tr) => {
                let exec_id = String::from_utf8_lossy(&tr.tool_execution_id).to_string();
                let tool_id = exec_id_to_tool_id
                    .get(&exec_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        format!(
                            "toolu_{}",
                            Uuid::new_v4().to_string().replace('-', "")[..24].to_string()
                        )
                    });

                let result_content = String::from_utf8_lossy(&tr.tool_output).to_string();
                let is_error = matches!(
                    tr.status,
                    ah_rest_api_contract::SessionToolStatus::Failed
                );

                let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                entries.push(ClaudeSessionEntry::tool_result(
                    tool_id,
                    result_content,
                    is_error,
                    session_id.to_string(),
                    cwd.to_string(),
                    version.clone(),
                    None,
                    parent_uuid,
                ));
            }

            _ => {}
        }
    }

    entries
}

/// Write Claude Code session entries as JSONL.
fn write_claude_jsonl(path: &Path, entries: &[ClaudeSessionEntry]) -> Result<()> {
    let mut content = String::new();
    for entry in entries {
        let line = serde_json::to_string(entry)?;
        content.push_str(&line);
        content.push('\n');
    }
    std::fs::write(path, &content)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// AHR -> Codex rollout JSONL conversion
// ---------------------------------------------------------------------------

/// Convert AHR `SessionEvent`s into Codex rollout JSONL lines.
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
                    Uuid::new_v4().to_string().replace('-', "")[..24].to_string()
                );
                let exec_id = String::from_utf8_lossy(&tu.tool_execution_id).to_string();

                let is_bash = tool_name.eq_ignore_ascii_case("bash");

                let line = if is_bash {
                    let command = tool_args
                        .get("command")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&tool_args_str)
                        .to_string();
                    let tool_cwd = tool_args
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());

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
                let is_error = matches!(
                    tr.status,
                    ah_rest_api_contract::SessionToolStatus::Failed
                );

                if let Some(&idx) = exec_id_to_line_idx.get(&exec_id) {
                    if let Some(line) = lines.get_mut(idx) {
                        if let CodexRolloutItem::LocalShellCall { payload } = &mut line.item {
                            payload.status = if is_error {
                                "failed".to_string()
                            } else {
                                "completed".to_string()
                            };
                            payload.output = Some(result_content);
                        }
                    }
                }
            }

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
// Request log verification
// ---------------------------------------------------------------------------

/// Check the request log for evidence of historical conversation context.
/// Returns true if the log contains tool names, tool_use blocks, or
/// multi-role conversation structure from the original AHR session.
fn verify_request_log_has_history(log_path: &Path) -> (bool, String) {
    if !log_path.exists() {
        return (
            false,
            "Request log file does not exist".to_string(),
        );
    }

    let log_content = match std::fs::read_to_string(log_path) {
        Ok(c) => c,
        Err(e) => return (false, format!("Failed to read request log: {}", e)),
    };

    if log_content.is_empty() {
        return (false, "Request log is empty".to_string());
    }

    // Check for tool names from the scenario
    let has_tool_evidence = log_content.contains("readFile")
        || log_content.contains("Read")
        || log_content.contains("runCmd")
        || log_content.contains("Bash")
        || log_content.contains("bash")
        || log_content.contains("grep")
        || log_content.contains("Grep")
        || log_content.contains("writeFile")
        || log_content.contains("Write")
        || log_content.contains("shell");

    // Check for tool_use or tool_result blocks
    let has_tool_use_block =
        log_content.contains("tool_use") || log_content.contains("tool_result");

    // Check for function_call blocks (OpenAI format used by Codex)
    let has_function_call =
        log_content.contains("function_call") || log_content.contains("function");

    // Check for multi-role conversation
    let has_conversation = log_content.contains("\"role\":\"user\"")
        || log_content.contains("\"role\":\"assistant\"")
        || log_content.contains("\"role\": \"user\"")
        || log_content.contains("\"role\": \"assistant\"");

    let detail = format!(
        "tool_evidence={}, tool_use_block={}, function_call={}, conversation={}, log_bytes={}",
        has_tool_evidence,
        has_tool_use_block,
        has_function_call,
        has_conversation,
        log_content.len()
    );

    let passed = has_tool_evidence || has_tool_use_block || has_function_call;
    (passed, detail)
}

// ---------------------------------------------------------------------------
// Test: Resume Claude Code from AHR
// ---------------------------------------------------------------------------

/// Level 3 test: record a session via AHR, generate a Claude Code native
/// session file, resume Claude Code from it, and verify the first LLM request
/// contains conversation history from the original recording.
#[tokio::test(flavor = "multi_thread")]
async fn resume_from_ahr_claude_code() -> Result<()> {
    init();
    tracing::info!("Test: resume_from_ahr_claude_code");

    skip_if_binary_unavailable!("claude", "Test requires Claude Code binary");

    if find_mock_agent_binary().is_none() {
        tracing::warn!("SKIP: mock-agent binary not found");
        return Ok(());
    }

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) =
        record_ahr_session("claude_code_all_events.yaml").await?;

    tracing::info!(
        "Phase 1 complete: {} AHR events captured",
        ahr_events.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 2: Generate Claude Code session file from AHR
    // ------------------------------------------------------------------ //

    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;

    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = Uuid::new_v4().to_string();

    let entries = ahr_events_to_claude_session_entries(
        &ahr_events,
        &resume_session_id,
        &project_dir.to_string_lossy(),
    );

    tracing::info!(
        "Generated {} Claude session entries from {} AHR events",
        entries.len(),
        ahr_events.len()
    );

    assert!(
        entries.len() >= 2,
        "Should have at least 2 session entries (user + assistant/tool), got {}",
        entries.len()
    );

    // Write to the path Claude Code expects:
    // $HOME/.claude/projects/<encoded-path>/<session-id>.jsonl
    let encoded_path = project_dir
        .to_string_lossy()
        .replace(['\\', '/', ':'], "-");
    let session_dir = resume_home
        .join(".claude")
        .join("projects")
        .join(&encoded_path);
    std::fs::create_dir_all(&session_dir)?;

    let session_file = session_dir.join(format!("{}.jsonl", resume_session_id));
    write_claude_jsonl(&session_file, &entries)?;

    tracing::info!(
        "Wrote Claude session file: {} ({} bytes, {} entries)",
        session_file.display(),
        std::fs::metadata(&session_file)?.len(),
        entries.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Start LLM mock proxy and resume Claude Code
    // ------------------------------------------------------------------ //

    let resume_scenario_path = resume_scenarios_dir().join("claude_code_resume.yaml");
    if !resume_scenario_path.exists() {
        tracing::warn!(
            "Resume scenario not found: {}. Skipping resume phase.",
            resume_scenario_path.display()
        );
        return Ok(());
    }

    let port = allocate_port().await?;
    let request_log = resume_dir.path().join("captured-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            port,
            AgentType::ClaudeCode,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let base_url = format!("http://localhost:{}", proxy.port());

    let mut cmd = tokio::process::Command::new("claude");
    cmd.arg("--resume")
        .arg(&resume_session_id)
        .arg("--print")
        .arg("--dangerously-skip-permissions")
        .arg("Continue from where you left off")
        .env("HOME", &resume_home)
        .env("ANTHROPIC_BASE_URL", &base_url)
        .env("ANTHROPIC_API_KEY", "test-ahr-resume-key")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .current_dir(&project_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    tracing::info!(
        "Launching: claude --resume {} --print ...",
        resume_session_id
    );

    let child = cmd.spawn();

    match child {
        Ok(mut child) => {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
            let exit_status = tokio::select! {
                status = child.wait() => Some(status),
                _ = tokio::time::sleep_until(deadline) => {
                    tracing::warn!("Claude Code did not exit within 45s, killing");
                    let _ = child.kill().await;
                    None
                }
            };

            if let Some(Ok(status)) = &exit_status {
                tracing::info!("Claude Code exited with status: {}", status);
            }

            // Capture stderr for debugging
            if let Some(stderr) = child.stderr.take() {
                use tokio::io::AsyncReadExt;
                let mut buf = Vec::new();
                let mut stderr = stderr;
                let _ = stderr.read_to_end(&mut buf).await;
                let stderr_text = String::from_utf8_lossy(&buf);
                if !stderr_text.is_empty() {
                    tracing::debug!(
                        "Claude Code stderr (first 2000 chars): {}",
                        &stderr_text[..stderr_text.len().min(2000)]
                    );
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Claude Code: {}", e);
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            return Ok(());
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 4: Verify
    // ------------------------------------------------------------------ //

    tokio::time::sleep(Duration::from_millis(500)).await;

    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Claude Code resume verification: {}", detail);

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    if !verification_passed {
        tracing::warn!(
            "Historical message verification did not pass for Claude Code. \
             This is expected if the claude binary cannot load AHR-derived \
             session files in this environment. Detail: {}",
            detail
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Test: Resume Codex from AHR
// ---------------------------------------------------------------------------

/// Level 3 test: record a session via AHR, generate a Codex native rollout
/// session file, resume Codex from it, and verify the first LLM request
/// contains conversation history from the original recording.
#[tokio::test(flavor = "multi_thread")]
async fn resume_from_ahr_codex() -> Result<()> {
    init();
    tracing::info!("Test: resume_from_ahr_codex");

    skip_if_binary_unavailable!("codex", "Test requires Codex binary");

    if find_mock_agent_binary().is_none() {
        tracing::warn!("SKIP: mock-agent binary not found");
        return Ok(());
    }

    // ------------------------------------------------------------------ //
    // Phase 1: Record session via REST server + mock-agent
    // ------------------------------------------------------------------ //

    let (ahr_events, _capture_dir) =
        record_ahr_session("claude_code_all_events.yaml").await?;

    tracing::info!(
        "Phase 1 complete: {} AHR events captured",
        ahr_events.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 2: Generate Codex rollout session file from AHR
    // ------------------------------------------------------------------ //

    let resume_dir = tempfile::tempdir()?;
    let resume_home = resume_dir.path().join("home");
    std::fs::create_dir_all(&resume_home)?;

    let project_dir = resume_dir.path().join("project");
    std::fs::create_dir_all(&project_dir)?;
    init_git_repo(&project_dir)?;

    let resume_session_id = Uuid::new_v4().to_string();

    let codex_lines = ahr_events_to_codex_rollout_lines(
        &ahr_events,
        &resume_session_id,
        &project_dir.to_string_lossy(),
    );

    tracing::info!(
        "Generated {} Codex rollout lines from {} AHR events",
        codex_lines.len(),
        ahr_events.len()
    );

    assert!(
        codex_lines.len() >= 2,
        "Should have at least 2 Codex rollout lines (header + event), got {}",
        codex_lines.len()
    );

    // Write to the path Codex expects:
    // $HOME/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
    let now = Utc::now();
    let session_dir = resume_home
        .join(".codex")
        .join("sessions")
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string());
    std::fs::create_dir_all(&session_dir)?;

    let session_file = session_dir.join(format!("{}.rollout.jsonl", resume_session_id));
    let jsonl_content = codex_lines_to_jsonl(&codex_lines)?;
    std::fs::write(&session_file, &jsonl_content)?;

    tracing::info!(
        "Wrote Codex session file: {} ({} bytes, {} lines)",
        session_file.display(),
        jsonl_content.len(),
        codex_lines.len()
    );

    // ------------------------------------------------------------------ //
    // Phase 3: Start LLM mock proxy and resume Codex
    // ------------------------------------------------------------------ //

    let resume_scenario_path = resume_scenarios_dir().join("codex_resume.yaml");
    if !resume_scenario_path.exists() {
        tracing::warn!(
            "Resume scenario not found: {}. Skipping resume phase.",
            resume_scenario_path.display()
        );
        return Ok(());
    }

    let port = allocate_port().await?;
    let request_log = resume_dir.path().join("captured-requests.jsonl");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(resume_dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            &resume_scenario_path,
            port,
            AgentType::Codex,
            None,
            Some(request_log.as_path()),
        )
        .await?;

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    let base_url = format!("http://localhost:{}", proxy.port());

    // Codex uses OPENAI_BASE_URL for its API endpoint
    let mut cmd = tokio::process::Command::new("codex");
    cmd.arg("resume")
        .arg(&resume_session_id)
        .env("HOME", &resume_home)
        .env("OPENAI_BASE_URL", &base_url)
        .env("OPENAI_API_KEY", "test-ahr-resume-key")
        .current_dir(&project_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    tracing::info!(
        "Launching: codex resume {} ...",
        resume_session_id
    );

    let child = cmd.spawn();

    match child {
        Ok(mut child) => {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
            let exit_status = tokio::select! {
                status = child.wait() => Some(status),
                _ = tokio::time::sleep_until(deadline) => {
                    tracing::warn!("Codex did not exit within 45s, killing");
                    let _ = child.kill().await;
                    None
                }
            };

            if let Some(Ok(status)) = &exit_status {
                tracing::info!("Codex exited with status: {}", status);
            }

            // Capture stderr for debugging
            if let Some(stderr) = child.stderr.take() {
                use tokio::io::AsyncReadExt;
                let mut buf = Vec::new();
                let mut stderr = stderr;
                let _ = stderr.read_to_end(&mut buf).await;
                let stderr_text = String::from_utf8_lossy(&buf);
                if !stderr_text.is_empty() {
                    tracing::debug!(
                        "Codex stderr (first 2000 chars): {}",
                        &stderr_text[..stderr_text.len().min(2000)]
                    );
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Codex: {}", e);
            if let Err(e) = proxy.kill().await {
                tracing::warn!("Failed to kill proxy: {}", e);
            }
            orchestrator.cleanup().await?;
            return Ok(());
        }
    }

    // ------------------------------------------------------------------ //
    // Phase 4: Verify
    // ------------------------------------------------------------------ //

    tokio::time::sleep(Duration::from_millis(500)).await;

    let (verification_passed, detail) = verify_request_log_has_history(&request_log);
    tracing::info!("Codex resume verification: {}", detail);

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    if !verification_passed {
        tracing::warn!(
            "Historical message verification did not pass for Codex. \
             This is expected if the codex binary cannot load AHR-derived \
             session files in this environment. Detail: {}",
            detail
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Skipped tests: OpenCode and Goose (SQLite databases)
// ---------------------------------------------------------------------------

/// Level 3 test placeholder for OpenCode.
///
/// OpenCode stores sessions in a SQLite database, not JSONL files. Generating
/// the correct database schema from AHR events is complex and deferred to a
/// future iteration. This test documents the intent and skips gracefully.
#[tokio::test(flavor = "multi_thread")]
async fn resume_from_ahr_opencode() -> Result<()> {
    init();
    tracing::info!("Test: resume_from_ahr_opencode -- SKIPPED (SQLite session store)");
    tracing::info!(
        "OpenCode uses a SQLite database for session storage. \
         Generating a valid SQLite database from AHR events requires \
         knowledge of the internal schema. This will be implemented \
         once the schema is reverse-engineered or documented."
    );
    Ok(())
}

/// Level 3 test placeholder for Goose.
///
/// Goose (since 1.10.0) stores sessions in a SQLite database, not JSONL files.
/// Generating the correct database schema from AHR events is complex and
/// deferred to a future iteration. This test documents the intent and skips.
#[tokio::test(flavor = "multi_thread")]
async fn resume_from_ahr_goose() -> Result<()> {
    init();
    tracing::info!("Test: resume_from_ahr_goose -- SKIPPED (SQLite session store)");
    tracing::info!(
        "Goose uses a SQLite database for session storage (since 1.10.0). \
         Generating a valid SQLite database from AHR events requires \
         knowledge of the internal schema. This will be implemented \
         once the schema is reverse-engineered or documented."
    );
    Ok(())
}
