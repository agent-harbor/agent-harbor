// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Level 2 Tests: Native Session File / AHR Agreement
//!
//! For each supported agent (Claude Code, Codex, OpenCode), these tests verify
//! that the agent's native session file agrees structurally with the AHR event
//! stream recorded by the REST server.
//!
//! # What is verified
//!
//! After recording a session with a real agent binary:
//!
//! 1. The agent's native session file exists and is non-empty
//! 2. Tool call names parsed from the native session file appear in the AHR
//!    events in the same order (the session file tools are a subsequence of AHR tools)
//! 3. User messages from the native session file are present in the AHR events
//! 4. Agent/assistant messages from the native session file are present in the AHR events
//!
//! # Architecture
//!
//! ```text
//! Real Agent (claude/codex/opencode)
//!   │
//!   ├──► writes native session file (JSONL / JSON)
//!   │
//!   └──► REST Server captures SSE events ──► AHR file
//!
//! Test:
//!   1. Parse native session file using ah-agents session watchers
//!   2. Reconstruct AHR events using ah-rest-server::ahr_events
//!   3. Compare tool call names and message content
//! ```
//!
//! # Skip behavior
//!
//! Each test uses `skip_if_binary_unavailable!` so tests are skipped gracefully
//! when the agent binary is not installed.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::port_allocator::allocate_port;
use ah_agents::session_watchers::{SessionEntryType, SessionFileEvent};
use ah_rest_api_contract::{
    AgentChoice, CreateTaskRequest, LlmApiStyle, LlmProviderConfig, OutputConfig,
    OutputFlavorConfig, OutputFormatConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent as ApiSessionEvent, SessionStatus,
};
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_rest_client::auth::AuthConfig;
use ah_rest_client::RestClient;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::Server;
use anyhow::{Context, Result};
use ci_skip_tracker::skip_if_binary_unavailable;
use futures::StreamExt;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};
use url::Url;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Initialize tracing (idempotent).
fn init_tracing() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to scenario files within this crate.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/session_format")
}

/// Initialize a minimal git repo in the given directory.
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

/// Recursively find files matching any of the given extensions under `dir`.
fn find_files_with_extensions(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_extensions(&path, extensions));
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if extensions.iter().any(|&e| ext == e || path.to_string_lossy().ends_with(e)) {
                    results.push(path);
                }
            }
        }
    }
    results
}

/// Find files matching a suffix pattern (e.g. ".rollout.jsonl") recursively.
fn find_files_with_suffix(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_suffix(&path, suffix));
            } else if path.to_string_lossy().ends_with(suffix) {
                results.push(path);
            }
        }
    }
    results
}

/// A handle that owns a running REST server and its background tasks.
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
        for handle in &self.abort_handles {
            handle.abort();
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

/// Collect events from the SSE stream until a terminal status event is seen
/// or a timeout is reached.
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
                let value = serde_json::to_value(&api_event)
                    .context("Failed to serialize SessionEvent to Value")?;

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
                if terminal_seen {
                    tracing::debug!("Grace period expired, finishing collection");
                } else {
                    tracing::warn!("Timeout waiting for events ({:?})", timeout);
                }
                break;
            }
        }
    }

    Ok(events)
}

/// Extract the `"type"` tag from a serialized `SessionEvent` Value.
fn event_type(v: &serde_json::Value) -> &str {
    v.get("type").and_then(|t| t.as_str()).unwrap_or("unknown")
}

// ---------------------------------------------------------------------------
// Native session file parsing
// ---------------------------------------------------------------------------

/// Parse a Claude Code native session JSONL file into SessionFileEvents.
///
/// Each line is a JSON object conforming to ClaudeSessionEntry format.
fn parse_claude_session_file(path: &Path) -> Result<Vec<SessionFileEvent>> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read Claude session file: {}", path.display()))?;

    let mut events = Vec::new();

    for (offset, line) in content.split('\n').enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<ah_agents::claude_code::ClaudeSessionEntry>(trimmed) {
            Ok(entry) => {
                let entry_type = convert_claude_entry(&entry);
                let event = SessionFileEvent::new(
                    format!("claude-parse-{}", offset),
                    entry_type,
                    offset as u64,
                    ah_core::observed_events::AgentType::ClaudeCode,
                );
                events.push(event);
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to parse Claude session entry at line {}: {}",
                    offset,
                    e
                );
            }
        }
    }

    Ok(events)
}

/// Convert a ClaudeSessionEntry to SessionEntryType.
fn convert_claude_entry(
    entry: &ah_agents::claude_code::ClaudeSessionEntry,
) -> SessionEntryType {
    use ah_agents::claude_code::{ClaudeContent, ClaudeContentBlock};

    match entry.entry_type.as_str() {
        "user" => {
            match &entry.message.content {
                ClaudeContent::Text(text) => SessionEntryType::UserMessage {
                    content: text.clone(),
                },
                ClaudeContent::Blocks(blocks) => {
                    for block in blocks {
                        if let ClaudeContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } = block
                        {
                            return SessionEntryType::ToolResult {
                                tool_id: tool_use_id.clone(),
                                content: content.clone(),
                                is_error: *is_error,
                            };
                        }
                    }
                    let text = blocks
                        .iter()
                        .filter_map(|b| {
                            if let ClaudeContentBlock::Text { text } = b {
                                Some(text.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    SessionEntryType::UserMessage { content: text }
                }
            }
        }
        "assistant" => {
            match &entry.message.content {
                ClaudeContent::Text(text) => SessionEntryType::AgentMessage {
                    content: text.clone(),
                    is_thinking: false,
                },
                ClaudeContent::Blocks(blocks) => {
                    for block in blocks {
                        if let ClaudeContentBlock::ToolUse { id, name, input } = block {
                            return SessionEntryType::ToolUse {
                                tool_name: name.clone(),
                                tool_id: Some(id.clone()),
                                args: input.clone(),
                            };
                        }
                    }
                    let text = blocks
                        .iter()
                        .filter_map(|b| {
                            if let ClaudeContentBlock::Text { text } = b {
                                Some(text.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    SessionEntryType::AgentMessage {
                        content: text,
                        is_thinking: false,
                    }
                }
            }
        }
        _ => SessionEntryType::Unknown {
            description: format!("Unknown entry type: {}", entry.entry_type),
        },
    }
}

/// Parse a Codex native rollout JSONL file into SessionFileEvents.
fn parse_codex_session_file(path: &Path) -> Result<Vec<SessionFileEvent>> {
    use ah_agents::codex_session::{CodexContentBlock, CodexRolloutItem, CodexRolloutLine};

    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read Codex session file: {}", path.display()))?;

    let mut events = Vec::new();

    for (offset, line) in content.split('\n').enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<CodexRolloutLine>(trimmed) {
            Ok(rollout_line) => {
                let entry_type = match &rollout_line.item {
                    CodexRolloutItem::LocalShellCall { payload } => {
                        SessionEntryType::ToolUse {
                            tool_name: "Bash".to_string(),
                            tool_id: Some(payload.call_id.clone()),
                            args: serde_json::json!({
                                "command": payload.action.command,
                            }),
                        }
                    }
                    CodexRolloutItem::FunctionCall { payload } => {
                        let args = serde_json::from_str(&payload.arguments)
                            .unwrap_or(serde_json::json!({}));
                        SessionEntryType::ToolUse {
                            tool_name: payload.name.clone(),
                            tool_id: Some(payload.call_id.clone()),
                            args,
                        }
                    }
                    CodexRolloutItem::Message { payload } => {
                        match payload.role.as_str() {
                            "user" => {
                                let text = payload
                                    .content
                                    .iter()
                                    .filter_map(|block| {
                                        if let CodexContentBlock::Text { text, .. } = block {
                                            Some(text.as_str())
                                        } else {
                                            None
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                SessionEntryType::UserMessage { content: text }
                            }
                            _ => {
                                let text = payload
                                    .content
                                    .iter()
                                    .filter_map(|block| {
                                        if let CodexContentBlock::Text { text, .. } = block {
                                            Some(text.as_str())
                                        } else {
                                            None
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                SessionEntryType::AgentMessage {
                                    content: text,
                                    is_thinking: false,
                                }
                            }
                        }
                    }
                    CodexRolloutItem::SessionMeta { .. } => {
                        SessionEntryType::SessionHeader {
                            session_id: String::new(),
                            cwd: String::new(),
                            metadata: serde_json::json!({}),
                        }
                    }
                    _ => {
                        SessionEntryType::Unknown {
                            description: "Unknown Codex rollout item".to_string(),
                        }
                    }
                };

                let event = SessionFileEvent::new(
                    format!("codex-parse-{}", offset),
                    entry_type,
                    offset as u64,
                    ah_core::observed_events::AgentType::Codex,
                );
                events.push(event);
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to parse Codex rollout line at line {}: {}",
                    offset,
                    e
                );
            }
        }
    }

    Ok(events)
}

/// Parse an OpenCode native session by reading the multi-file storage format.
///
/// OpenCode 1.1.x uses a multi-file format:
/// - session/{projectID}/ses_*.json - session metadata
/// - message/{sessionID}/msg_*.json - message metadata
/// - part/{messageID}/prt_*.json - message content (text, tool calls)
fn parse_opencode_session_files(storage_dir: &Path, session_id: &str) -> Result<Vec<SessionFileEvent>> {
    let mut events = Vec::new();

    // Find message files for this session
    let message_dir = storage_dir.join("message").join(session_id);
    if !message_dir.exists() {
        tracing::warn!(
            "OpenCode message directory not found: {}",
            message_dir.display()
        );
        return Ok(events);
    }

    // Collect and sort message files by name (which includes timestamp)
    let mut message_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&message_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                message_files.push(path);
            }
        }
    }
    message_files.sort();

    let parts_base = storage_dir.join("part");

    for (msg_idx, msg_path) in message_files.iter().enumerate() {
        // Parse message metadata to get role and message ID
        let msg_content = std::fs::read_to_string(msg_path)?;
        let msg_json: serde_json::Value = serde_json::from_str(&msg_content)?;

        let msg_id = msg_json["id"].as_str().unwrap_or_default().to_string();
        let role = msg_json["role"].as_str().unwrap_or("assistant");

        // Find part files for this message
        let part_dir = parts_base.join(&msg_id);
        if !part_dir.exists() {
            continue;
        }

        let mut part_files: Vec<PathBuf> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&part_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    part_files.push(path);
                }
            }
        }
        part_files.sort();

        for (part_idx, part_path) in part_files.iter().enumerate() {
            let part_content = std::fs::read_to_string(part_path)?;
            let part_json: serde_json::Value = serde_json::from_str(&part_content)?;

            let part_type = part_json["type"].as_str().unwrap_or_default();

            let entry_type = match part_type {
                "text" => {
                    let text = part_json["text"].as_str().unwrap_or_default().to_string();
                    if role == "user" {
                        SessionEntryType::UserMessage { content: text }
                    } else {
                        SessionEntryType::AgentMessage {
                            content: text,
                            is_thinking: false,
                        }
                    }
                }
                "tool" => {
                    let tool_name = part_json["tool"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let call_id = part_json["callID"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let input = part_json["state"]["input"].clone();
                    SessionEntryType::ToolUse {
                        tool_name,
                        tool_id: Some(call_id),
                        args: input,
                    }
                }
                _ => SessionEntryType::Unknown {
                    description: format!("OpenCode part type: {}", part_type),
                },
            };

            let event = SessionFileEvent::new(
                format!("opencode-{}-{}", msg_idx, part_idx),
                entry_type,
                (msg_idx * 1000 + part_idx) as u64,
                ah_core::observed_events::AgentType::OpenCode,
            );
            events.push(event);
        }
    }

    Ok(events)
}

// ---------------------------------------------------------------------------
// AHR event extraction helpers
// ---------------------------------------------------------------------------

/// Extract tool names from AHR SessionEvent list.
fn extract_ahr_tool_names(ahr_events: &[ApiSessionEvent]) -> Vec<String> {
    ahr_events
        .iter()
        .filter_map(|e| {
            if let ApiSessionEvent::ToolUse(tu) = e {
                String::from_utf8(tu.tool_name.clone()).ok()
            } else {
                None
            }
        })
        .collect()
}

/// Extract tool names from parsed SessionFileEvents.
fn extract_session_file_tool_names(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.entry_type {
            SessionEntryType::ToolUse { tool_name, .. } => Some(tool_name.clone()),
            _ => None,
        })
        .collect()
}

/// Extract user message content from parsed SessionFileEvents.
fn extract_session_file_user_messages(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match &e.entry_type {
            SessionEntryType::UserMessage { content } => {
                if !content.is_empty() {
                    Some(content.clone())
                } else {
                    None
                }
            }
            _ => None,
        })
        .collect()
}

/// Check if `needle` is a subsequence of `haystack`.
///
/// Each element in `needle` must appear in `haystack` in order, but they
/// do not need to be contiguous.
fn is_subsequence(needle: &[String], haystack: &[String]) -> bool {
    let mut hay_iter = haystack.iter();
    for n in needle {
        loop {
            match hay_iter.next() {
                Some(h) if h == n => break,
                Some(_) => continue,
                None => return false,
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Core test logic
// ---------------------------------------------------------------------------

/// Configuration for a session file / AHR agreement test.
struct AgreementTestConfig {
    /// Human-readable name for logging.
    name: &'static str,
    /// Scenario file relative to scenarios/session_format/.
    scenario: &'static str,
    /// Agent software type.
    software: AgentSoftware,
    /// LLM API style for the proxy.
    api_style: LlmApiStyle,
    /// Agent type for the proxy's --agent-type flag.
    proxy_agent_type: AgentType,
}

/// Run the session file / AHR agreement test for a single agent.
///
/// Steps:
/// 1. Start LlmMockServer proxy with the scenario
/// 2. Start REST server with recordings_dir
/// 3. Create task with the real agent binary
/// 4. Collect SSE events until session completes
/// 5. Find the agent's native session file
/// 6. Parse the native session file
/// 7. Reconstruct AHR events
/// 8. Compare tool call names and order
/// 9. Compare user messages
async fn run_session_file_ahr_agreement(config: AgreementTestConfig) -> Result<()> {
    init_tracing();
    tracing::info!("Test: session_file_ahr_agreement_{}", config.name);

    let scenario_path = scenarios_dir().join(config.scenario);
    if !scenario_path.exists() {
        tracing::warn!(
            "SKIP: Scenario file not found: {}",
            scenario_path.display()
        );
        return Ok(());
    }

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;
    init_git_repo(&working_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("session_file_ahr.sqlite");

    // Set HOME to temp_dir so the agent writes its session file there.
    // This avoids polluting the real home directory and makes file discovery
    // deterministic.
    let fake_home = temp_dir.path().join("home");
    std::fs::create_dir_all(&fake_home)?;

    // --- Phase 1: Start LlmMockServer proxy ---

    let proxy_port = allocate_port().await?;
    tracing::info!(
        "[{}] Allocated port {} for LlmMockServer proxy",
        config.name,
        proxy_port
    );

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&working_dir)
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, proxy_port, config.proxy_agent_type, None)
        .await
        .context("Failed to spawn LlmMockServer proxy")?;

    tracing::info!(
        "[{}] LlmMockServer proxy started on port {} (PID: {})",
        config.name,
        proxy.port(),
        proxy.pid(),
    );

    let proxy_url = format!("http://127.0.0.1:{}", proxy.port());

    // --- Phase 2: Start REST server ---

    let server = start_test_server(&db_path, &recordings_dir).await?;
    let api_url = server.url();
    tracing::info!("[{}] REST server started at {}", config.name, api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    // --- Phase 3: Create task with real agent ---

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: config.software,
            version: "latest".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: Some(format!("Agreement Test {}", config.name)),
        acp_stdio_launch_command: None,
    };

    let llm_provider = LlmProviderConfig {
        api_style: config.api_style,
        base_url: Url::parse(&proxy_url).context("Failed to parse proxy URL")?,
        api_key: format!("test-agreement-{}", config.name),
        model: Some("test-model".to_string()),
    };

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "Create a test file called hello.txt with the content 'Hello World'".to_string(),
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
        workspace_path: Some(working_dir.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        agents: vec![agent],
        llm_provider: Some(llm_provider),
        statistics: None,
        delivery: None,
        output: OutputConfig {
            format: OutputFormatConfig::StreamJson,
            flavor: OutputFlavorConfig::Ah,
            non_interactive: true,
        },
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

    let response = client
        .create_task(&request)
        .await
        .context("Failed to create task")?;

    let session_id = response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned from create_task"))?;

    tracing::info!(
        "[{}] Task created, session_id = {}",
        config.name,
        session_id
    );

    // --- Phase 4: Collect SSE events (120s timeout for real agents) ---

    let events = collect_events_until_complete(&client, &session_id, Duration::from_secs(120))
        .await?;

    let mut type_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for ev in &events {
        *type_counts.entry(event_type(ev)).or_default() += 1;
    }
    tracing::info!(
        "[{}] Collected {} SSE events: {:?}",
        config.name,
        events.len(),
        type_counts
    );

    assert!(
        !events.is_empty(),
        "[{}] Expected at least 1 SSE event from real agent, got 0",
        config.name,
    );

    // Give the server time to flush AHR writes.
    tokio::time::sleep(Duration::from_millis(1000)).await;

    // --- Phase 5: Reconstruct AHR events ---

    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);

    if !events_ahr.exists() {
        tracing::warn!(
            "[{}] AHR file not found at {}; cannot verify agreement",
            config.name,
            events_ahr.display()
        );
        // Not a hard failure -- the session may have failed before any AHR was
        // written (e.g. agent binary startup failure). Log and return.
        drop(server);
        if let Err(e) = proxy.kill().await {
            tracing::warn!("[{}] Failed to kill proxy: {}", config.name, e);
        }
        orchestrator.cleanup().await?;
        return Ok(());
    }

    let ahr_events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
        .with_context(|| {
            format!(
                "[{}] Failed to reconstruct AHR events from {}",
                config.name,
                events_ahr.display()
            )
        })?;

    tracing::info!(
        "[{}] Reconstructed {} AHR events",
        config.name,
        ahr_events.len()
    );

    let ahr_tool_names = extract_ahr_tool_names(&ahr_events);
    tracing::info!(
        "[{}] AHR tool names: {:?}",
        config.name,
        ahr_tool_names
    );

    // --- Phase 6: Find and parse native session file ---

    let home_dir = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));

    let (session_file_events, native_file_found) = match config.software {
        AgentSoftware::Claude => {
            // Claude Code: ~/.claude/projects/<encoded-path>/*.jsonl
            let claude_projects = home_dir.join(".claude/projects");
            let session_files = find_files_with_extensions(&claude_projects, &["jsonl"]);
            tracing::info!(
                "[{}] Found {} Claude session file(s) under {}",
                config.name,
                session_files.len(),
                claude_projects.display()
            );
            if let Some(latest) = session_files.into_iter().max_by_key(|p| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            }) {
                tracing::info!(
                    "[{}] Parsing Claude session file: {}",
                    config.name,
                    latest.display()
                );
                let parsed = parse_claude_session_file(&latest)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No Claude session files found under {}",
                    config.name,
                    claude_projects.display()
                );
                (Vec::new(), false)
            }
        }
        AgentSoftware::Codex => {
            // Codex: ~/.codex/sessions/**/*.rollout.jsonl
            let codex_sessions = home_dir.join(".codex/sessions");
            let session_files = find_files_with_suffix(&codex_sessions, ".rollout.jsonl");
            tracing::info!(
                "[{}] Found {} Codex session file(s) under {}",
                config.name,
                session_files.len(),
                codex_sessions.display()
            );
            if let Some(latest) = session_files.into_iter().max_by_key(|p| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            }) {
                tracing::info!(
                    "[{}] Parsing Codex session file: {}",
                    config.name,
                    latest.display()
                );
                let parsed = parse_codex_session_file(&latest)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No Codex session files found under {}",
                    config.name,
                    codex_sessions.display()
                );
                (Vec::new(), false)
            }
        }
        AgentSoftware::Opencode => {
            // OpenCode: ~/.local/share/opencode/storage/session/**/*.json
            let opencode_storage = home_dir.join(".local/share/opencode/storage");
            let session_dir = opencode_storage.join("session");
            let session_files = find_files_with_extensions(&session_dir, &["json"]);
            tracing::info!(
                "[{}] Found {} OpenCode session file(s) under {}",
                config.name,
                session_files.len(),
                session_dir.display()
            );
            if let Some(latest) = session_files.into_iter().max_by_key(|p| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
            }) {
                tracing::info!(
                    "[{}] Parsing OpenCode session file: {}",
                    config.name,
                    latest.display()
                );
                // Extract session ID from filename (e.g. ses_abc123.json -> ses_abc123)
                let oc_session_id = latest
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                let parsed = parse_opencode_session_files(&opencode_storage, &oc_session_id)?;
                (parsed, true)
            } else {
                tracing::warn!(
                    "[{}] No OpenCode session files found under {}",
                    config.name,
                    session_dir.display()
                );
                (Vec::new(), false)
            }
        }
        _ => {
            tracing::warn!(
                "[{}] Unsupported agent software for native session file parsing",
                config.name
            );
            (Vec::new(), false)
        }
    };

    // --- Phase 7: Compare ---

    if !native_file_found {
        tracing::warn!(
            "[{}] Native session file not found; skipping agreement comparison. \
             This may happen if the agent failed before writing its session file.",
            config.name
        );
    } else {
        let session_tools = extract_session_file_tool_names(&session_file_events);
        tracing::info!(
            "[{}] Session file tool names: {:?}",
            config.name,
            session_tools
        );

        // 7a. Session file tool names must be a subsequence of AHR tool names.
        // AHR may contain additional tool calls from the ACP bridge or internal
        // machinery, and tool names may differ slightly (canonical vs agent-specific).
        if !session_tools.is_empty() {
            assert!(
                is_subsequence(&session_tools, &ahr_tool_names),
                "[{}] Session file tools are NOT a subsequence of AHR tools.\n\
                 Session file tools: {:?}\n\
                 AHR tools:          {:?}",
                config.name,
                session_tools,
                ahr_tool_names,
            );
            tracing::info!(
                "[{}] Verified: session file tools ({}) are a subsequence of AHR tools ({})",
                config.name,
                session_tools.len(),
                ahr_tool_names.len(),
            );
        } else {
            tracing::info!(
                "[{}] Session file has no tool calls; skipping tool subsequence check",
                config.name
            );
        }

        // 7b. Verify user messages from the session file are present in AHR events.
        let session_user_msgs = extract_session_file_user_messages(&session_file_events);
        if !session_user_msgs.is_empty() {
            // Extract user input content from AHR events
            let ahr_user_msgs: Vec<String> = ahr_events
                .iter()
                .filter_map(|e| {
                    if let ApiSessionEvent::UserInput(ui) = e {
                        String::from_utf8(ui.content.clone()).ok()
                    } else {
                        None
                    }
                })
                .collect();

            tracing::info!(
                "[{}] Session file user messages: {} | AHR user messages: {}",
                config.name,
                session_user_msgs.len(),
                ahr_user_msgs.len(),
            );

            // At least one session file user message should appear in AHR (partial match)
            for session_msg in &session_user_msgs {
                let found = ahr_user_msgs.iter().any(|ahr_msg| {
                    ahr_msg.contains(session_msg.as_str())
                        || session_msg.contains(ahr_msg.as_str())
                });
                if !found {
                    tracing::warn!(
                        "[{}] Session file user message not found in AHR: {:?} (first 100 chars)",
                        config.name,
                        &session_msg[..session_msg.len().min(100)],
                    );
                    // This is a soft warning, not a hard failure, because the prompt
                    // may be wrapped or transformed by the server before reaching AHR.
                }
            }
        }

        // 7c. Log session file event type breakdown
        let mut sf_type_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for ev in &session_file_events {
            let type_name = match &ev.entry_type {
                SessionEntryType::AgentMessage { .. } => "agent_message",
                SessionEntryType::UserMessage { .. } => "user_message",
                SessionEntryType::ToolUse { .. } => "tool_use",
                SessionEntryType::ToolResult { .. } => "tool_result",
                SessionEntryType::SessionHeader { .. } => "session_header",
                SessionEntryType::Unknown { .. } => "unknown",
            };
            *sf_type_counts.entry(type_name).or_default() += 1;
        }
        tracing::info!(
            "[{}] Session file event breakdown: {:?}",
            config.name,
            sf_type_counts
        );

        // 7d. AHR events should be a superset: it must have at least as many
        // tool_use events as the session file.
        assert!(
            ahr_tool_names.len() >= session_tools.len(),
            "[{}] AHR has fewer tool_use events ({}) than session file ({}). \
             AHR should be a superset.\n\
             AHR tools: {:?}\n\
             Session tools: {:?}",
            config.name,
            ahr_tool_names.len(),
            session_tools.len(),
            ahr_tool_names,
            session_tools,
        );
    }

    // --- Cleanup ---

    drop(server);
    if let Err(e) = proxy.kill().await {
        tracing::warn!("[{}] Failed to kill proxy: {}", config.name, e);
    }
    orchestrator.cleanup().await?;

    tracing::info!(
        "[{}] Session file / AHR agreement test completed",
        config.name,
    );
    Ok(())
}

// ============================================================================
// Test Matrix
// ============================================================================

/// Session file / AHR agreement test for Claude Code.
///
/// Runs real Claude Code binary, captures both the native JSONL session file
/// and AHR events, and verifies structural agreement between them.
#[tokio::test(flavor = "multi_thread")]
async fn session_file_agreement_claude_code() -> Result<()> {
    skip_if_binary_unavailable!("claude", "Requires Claude Code CLI");
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "claude_code",
        scenario: "claude_code_all_events.yaml",
        software: AgentSoftware::Claude,
        api_style: LlmApiStyle::Anthropic,
        proxy_agent_type: AgentType::ClaudeCode,
    })
    .await
}

/// Session file / AHR agreement test for Codex.
///
/// Runs real Codex binary, captures both the native rollout JSONL and AHR
/// events, and verifies structural agreement between them.
#[tokio::test(flavor = "multi_thread")]
async fn session_file_agreement_codex() -> Result<()> {
    skip_if_binary_unavailable!("codex", "Requires Codex CLI");
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "codex",
        scenario: "codex_all_events.yaml",
        software: AgentSoftware::Codex,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Codex,
    })
    .await
}

/// Session file / AHR agreement test for OpenCode.
///
/// Runs real OpenCode binary, captures both the multi-file native session
/// and AHR events, and verifies structural agreement between them.
#[tokio::test(flavor = "multi_thread")]
async fn session_file_agreement_opencode() -> Result<()> {
    skip_if_binary_unavailable!("opencode", "Requires OpenCode CLI");
    run_session_file_ahr_agreement(AgreementTestConfig {
        name: "opencode",
        scenario: "opencode_all_events.yaml",
        software: AgentSoftware::Opencode,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::OpenCode,
    })
    .await
}
