// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Capture Matrix E2E Tests
//!
//! This test matrix drives mock-agent through each supported agent's scenario
//! via the REST server's task executor path (POST /api/v1/tasks), verifying
//! EXACT event matching against scenario prescriptions.
//!
//! For each agent scenario (Claude Code, Codex, OpenCode):
//! 1. Parse the scenario YAML to extract expected events (tool names, counts)
//! 2. Start a REST server with `recordings_dir` configured
//! 3. Create a task via POST /api/v1/tasks with mock-agent replaying the scenario
//! 4. Collect SSE events until the session completes
//! 5. Verify:
//!    a. Each prescribed `agentToolUse` with `toolName: X` has a matching
//!       `tool_use` SSE event with the same tool name
//!    b. Total tool_use event count matches scenario prescription count
//!    c. Thinking/thought events appear when scenario has `llmResponse.think` blocks
//!    d. AHR file exists for the session
//!    e. AHR event count matches SSE event count (within tolerance)
//!    f. AHR events contain the same tool names as SSE events
//!    g. Paginated history endpoint returns events with matching total count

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
use futures::StreamExt;
use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

// ---------------------------------------------------------------------------
// Scenario expectations (parsed from YAML)
// ---------------------------------------------------------------------------

/// Expectations extracted from a scenario YAML file.
#[derive(Debug)]
struct ScenarioExpectations {
    /// Expected tool calls: (toolName, toolCallId) for ALL roles combined.
    expected_tools: Vec<(String, String)>,
    /// Expected tool calls for the main_agent role only.
    expected_main_agent_tools: Vec<(String, String)>,
    /// Expected tool calls for sub_agent roles.
    expected_sub_agent_tools: Vec<(String, String)>,
    /// Number of `llmResponse` blocks that contain an `assistant` section.
    expected_llm_responses: usize,
    /// Number of `think` blocks across all `llmResponse` entries.
    expected_think_blocks: usize,
    /// Whether the scenario has sub-agent events (role: sub_agent).
    has_sub_agents: bool,
    /// Set of distinct roles in the scenario.
    roles: HashSet<String>,
}

/// Parse a scenario YAML file and extract expected events.
fn parse_scenario_expectations(scenario_path: &Path) -> Result<ScenarioExpectations> {
    let content = std::fs::read_to_string(scenario_path)
        .with_context(|| format!("Failed to read scenario file: {}", scenario_path.display()))?;
    let yaml: serde_yaml::Value = serde_yaml::from_str(&content)
        .with_context(|| format!("Failed to parse scenario YAML: {}", scenario_path.display()))?;

    let empty_seq = vec![];
    let timeline = yaml["timeline"].as_sequence().unwrap_or(&empty_seq);

    let mut expected_tools = Vec::new();
    let mut expected_main_agent_tools = Vec::new();
    let mut expected_sub_agent_tools = Vec::new();
    let mut expected_llm_responses: usize = 0;
    let mut expected_think_blocks: usize = 0;
    let mut roles = HashSet::new();

    for event in timeline {
        // Determine the role for this timeline entry (default: main_agent).
        let role = event["role"].as_str().unwrap_or("main_agent");
        roles.insert(role.to_string());

        // Check for agentToolUse
        if let Some(tool_use) = event.get("agentToolUse") {
            if let Some(tool_name) = tool_use["toolName"].as_str() {
                let tool_id = tool_use["toolCallId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let entry = (tool_name.to_string(), tool_id);
                expected_tools.push(entry.clone());
                if role == "sub_agent" {
                    expected_sub_agent_tools.push(entry);
                } else {
                    expected_main_agent_tools.push(entry);
                }
            }
        }

        // Check for llmResponse
        if let Some(llm_resp) = event.get("llmResponse") {
            if let Some(items) = llm_resp.as_sequence() {
                for item in items {
                    if item.get("assistant").is_some() {
                        expected_llm_responses += 1;
                    }
                    if item.get("think").is_some() {
                        expected_think_blocks += 1;
                    }
                }
            }
        }
    }

    let has_sub_agents = roles.contains("sub_agent");

    Ok(ScenarioExpectations {
        expected_tools,
        expected_main_agent_tools,
        expected_sub_agent_tools,
        expected_llm_responses,
        expected_think_blocks,
        has_sub_agents,
        roles,
    })
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for a single agent scenario test in the matrix.
struct AgentTestConfig {
    /// Human-readable name for logging.
    name: &'static str,
    /// Scenario file path relative to the crate's `scenarios/session_format/` directory.
    scenario: &'static str,
}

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

/// Locate the mock-agent binary (target/debug or on PATH).
fn find_mock_agent_binary() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent()?.parent()?.parent()?;
    let debug_bin = repo_root.join("target/debug/mock-agent");
    if debug_bin.exists() {
        return Some(debug_bin);
    }
    which::which("mock-agent").ok()
}

/// Recursively find all `.ahr` files under a directory.
fn find_ahr_files(dir: &Path) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_ahr_files(&path));
            } else if path.extension().and_then(|e| e.to_str()) == Some("ahr") {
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

/// Start a REST server backed by the given SQLite database file with
/// recordings_dir configured for AHR file output.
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

    // Brief pause to let the accept loop start.
    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok(TestServerHandle {
        addr,
        abort_handles: bg_abort_handles,
    })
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

/// Create a task via the REST API with mock-agent replaying the given scenario.
/// Returns the first session ID.
async fn create_task_with_scenario(
    client: &RestClient,
    scenario_path: &Path,
    mock_agent_binary: &Path,
    working_dir: &Path,
) -> Result<String> {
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
        display_name: Some("Session Capture Matrix Agent".to_string()),
        acp_stdio_launch_command: Some(launch_cmd),
    };

    let request = CreateTaskRequest {
        tenant_id: None,
        project_id: None,
        prompt: "Test session capture".to_string(),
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
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None, // Native executor (default) -- launches agent directly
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

    response
        .session_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No session IDs returned from create_task"))
}

/// Collect events from the SSE stream until a terminal status event is seen
/// or a timeout is reached. Returns `serde_json::Value` representations.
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
                tracing::debug!("SSE event: {}", value);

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

/// Extract the tool name string from a serialized `SessionEvent` Value.
///
/// The `tool_name` field is `Vec<u8>` in the struct, so serde serializes it
/// as a JSON array of integers (byte values). This helper decodes that back
/// to a UTF-8 string.
fn extract_tool_name(event: &serde_json::Value) -> Option<String> {
    let tool_name_val = event.get("tool_name")?;

    // First try as a string (in case serde serialization ever changes).
    if let Some(s) = tool_name_val.as_str() {
        return Some(s.to_string());
    }

    // Otherwise decode from byte array.
    if let Some(arr) = tool_name_val.as_array() {
        let bytes: Vec<u8> = arr
            .iter()
            .filter_map(|b| b.as_u64().map(|n| n as u8))
            .collect();
        return String::from_utf8(bytes).ok();
    }

    None
}

// ---------------------------------------------------------------------------
// Core test logic
// ---------------------------------------------------------------------------

/// Run the session capture test for a single agent scenario configuration.
///
/// This function:
/// 1. Parses the scenario YAML to extract expected events
/// 2. Starts a REST server with recordings_dir configured
/// 3. Creates a task via POST /api/v1/tasks with mock-agent replaying the scenario
/// 4. Collects SSE events until session completes
/// 5. Verifies exact event matching against scenario prescriptions
/// 6. Verifies AHR files exist and contain matching events
/// 7. Verifies paginated history endpoint
async fn run_agent_session_capture(config: AgentTestConfig) -> Result<()> {
    init_tracing();
    tracing::info!("Test: agent_session_capture_{}", config.name);

    let scenario_path = scenarios_dir().join(config.scenario);
    if !scenario_path.exists() {
        tracing::warn!(
            "SKIP: Scenario file not found: {}",
            scenario_path.display()
        );
        return Ok(());
    }

    // --- Phase 0: Parse scenario expectations ---

    let expectations = parse_scenario_expectations(&scenario_path)?;
    tracing::info!(
        "[{}] Scenario expectations: {} total tools ({} main, {} sub-agent), \
         {} llm responses, {} think blocks, {} roles {:?}, has_sub_agents={}",
        config.name,
        expectations.expected_tools.len(),
        expectations.expected_main_agent_tools.len(),
        expectations.expected_sub_agent_tools.len(),
        expectations.expected_llm_responses,
        expectations.expected_think_blocks,
        expectations.roles.len(),
        expectations.roles,
        expectations.has_sub_agents,
    );

    let mock_agent_binary = match find_mock_agent_binary() {
        Some(b) => b,
        None => {
            tracing::warn!("SKIP: mock-agent binary not found (cargo build -p mock-agent)");
            return Ok(());
        }
    };

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;
    init_git_repo(&working_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("session_capture.sqlite");

    // --- Phase 1: Start REST server with recordings_dir ---

    let server = start_test_server(&db_path, &recordings_dir).await?;
    let api_url = server.url();
    tracing::info!("[{}] REST server started at {}", config.name, api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    // --- Phase 2: Create task via POST /api/v1/tasks ---

    let session_id = create_task_with_scenario(
        &client,
        &scenario_path,
        &mock_agent_binary,
        &working_dir,
    )
    .await?;
    tracing::info!(
        "[{}] Task created, session_id = {}",
        config.name,
        session_id
    );

    // --- Phase 3: Collect SSE events until session completes ---

    let events = collect_events_until_complete(
        &client,
        &session_id,
        Duration::from_secs(60),
    )
    .await?;

    // Log event type breakdown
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

    // --- Phase 4: Verify EXACT event matching against scenario ---

    // 4a. Extract tool names from SSE tool_use events
    let captured_tools: Vec<String> = events
        .iter()
        .filter(|e| event_type(e) == "tool_use")
        .filter_map(|e| extract_tool_name(e))
        .collect();

    tracing::info!(
        "[{}] Captured tool names from SSE: {:?}",
        config.name,
        captured_tools
    );

    // 4b. Verify each prescribed tool appears in captured events
    let expected_tool_names: Vec<&str> = expectations
        .expected_tools
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();

    for (expected_tool, tool_id) in &expectations.expected_tools {
        assert!(
            captured_tools.iter().any(|t| t == expected_tool),
            "[{}] Expected tool '{}' (id: {}) not found in captured SSE events. \
             Captured: {:?}",
            config.name,
            expected_tool,
            tool_id,
            captured_tools
        );
    }

    // 4c. Verify total tool_use count matches scenario prescription count
    assert_eq!(
        captured_tools.len(),
        expectations.expected_tools.len(),
        "[{}] Tool count mismatch: expected {} tools, captured {}. \
         Expected: {:?}, Captured: {:?}",
        config.name,
        expectations.expected_tools.len(),
        captured_tools.len(),
        expected_tool_names,
        captured_tools,
    );

    // 4d. Verify thinking/thought events when scenario has think blocks
    if expectations.expected_think_blocks > 0 {
        let thought_count = type_counts.get("thought").copied().unwrap_or(0)
            + type_counts.get("log").copied().unwrap_or(0);
        assert!(
            thought_count >= 1,
            "[{}] Scenario has {} think blocks but no thought/log events in SSE. Types: {:?}",
            config.name,
            expectations.expected_think_blocks,
            type_counts
        );
        tracing::info!(
            "[{}] Verified {} thought/log events for {} expected think blocks",
            config.name,
            thought_count,
            expectations.expected_think_blocks
        );
    }

    // 4e. Verify tool_use events appear in the correct order
    //     (the mock-agent replays events sequentially, so order should be preserved)
    for (i, (expected_name, _)) in expectations.expected_tools.iter().enumerate() {
        if i < captured_tools.len() {
            assert_eq!(
                &captured_tools[i],
                expected_name,
                "[{}] Tool at position {} mismatch: expected '{}', got '{}'. \
                 Full expected order: {:?}, Full captured order: {:?}",
                config.name,
                i,
                expected_name,
                captured_tools[i],
                expected_tool_names,
                captured_tools,
            );
        }
    }

    // --- Phase 5: Verify AHR files ---

    // Give the server a moment to flush AHR writes.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let ahr_files = find_ahr_files(&recordings_dir);
    tracing::info!(
        "[{}] Found {} AHR file(s) in recordings_dir",
        config.name,
        ahr_files.len()
    );

    assert!(
        !ahr_files.is_empty(),
        "[{}] Expected at least one AHR file in {}",
        config.name,
        recordings_dir.display()
    );

    // 5a. Check the per-session AHR file specifically
    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    assert!(
        events_ahr.exists(),
        "[{}] AHR file missing for session {}: expected at {}",
        config.name,
        session_id,
        events_ahr.display()
    );

    let ahr_size = std::fs::metadata(&events_ahr)
        .map(|m| m.len())
        .unwrap_or(0);
    assert!(
        ahr_size > 0,
        "[{}] AHR file exists but is empty: {}",
        config.name,
        events_ahr.display()
    );

    // 5b. Reconstruct events from AHR and verify counts
    let ahr_events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
        .with_context(|| {
            format!(
                "[{}] Failed to reconstruct AHR events from {}",
                config.name,
                events_ahr.display()
            )
        })?;

    tracing::info!(
        "[{}] AHR has {} events (SSE had {})",
        config.name,
        ahr_events.len(),
        events.len()
    );

    // AHR event count should be close to SSE event count (within 2 for shutdown artifacts).
    let ahr_sse_diff = (ahr_events.len() as i64 - events.len() as i64).unsigned_abs() as usize;
    assert!(
        ahr_sse_diff <= 2,
        "[{}] AHR event count ({}) differs from SSE event count ({}) by {} (max tolerance: 2)",
        config.name,
        ahr_events.len(),
        events.len(),
        ahr_sse_diff,
    );

    // 5c. Verify AHR contains the same tool names as SSE events
    // Extract tool names from ToolUse events in AHR
    let ahr_tool_use_names: Vec<String> = ahr_events
        .iter()
        .filter_map(|e| {
            if let ApiSessionEvent::ToolUse(tu) = e {
                String::from_utf8(tu.tool_name.clone()).ok()
            } else {
                None
            }
        })
        .collect();

    tracing::info!(
        "[{}] AHR tool_use names: {:?}",
        config.name,
        ahr_tool_use_names
    );

    // Verify AHR tool_use names match SSE tool_use names
    assert_eq!(
        ahr_tool_use_names.len(),
        captured_tools.len(),
        "[{}] AHR tool_use count ({}) differs from SSE tool_use count ({}). \
         AHR: {:?}, SSE: {:?}",
        config.name,
        ahr_tool_use_names.len(),
        captured_tools.len(),
        ahr_tool_use_names,
        captured_tools,
    );

    for (i, (ahr_name, sse_name)) in ahr_tool_use_names
        .iter()
        .zip(captured_tools.iter())
        .enumerate()
    {
        assert_eq!(
            ahr_name, sse_name,
            "[{}] AHR/SSE tool name mismatch at position {}: AHR='{}', SSE='{}'",
            config.name, i, ahr_name, sse_name,
        );
    }

    // --- Phase 6: Verify paginated history endpoint ---

    let http = reqwest::Client::new();
    let history_url = format!(
        "{}/api/v1/sessions/{}/events/history?limit=50",
        api_url, session_id
    );

    let resp = http
        .get(&history_url)
        .send()
        .await
        .context("Failed to query history endpoint")?;

    assert!(
        resp.status().is_success(),
        "[{}] History endpoint returned non-success status: {}",
        config.name,
        resp.status()
    );

    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    let history_count = body["events"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);
    let total = body["total_count"].as_u64().unwrap_or(0) as usize;

    tracing::info!(
        "[{}] History endpoint: {} events in page (total: {})",
        config.name,
        history_count,
        total
    );

    assert!(
        history_count > 0,
        "[{}] Paginated history endpoint returned 0 events but AHR file exists with {} events",
        config.name,
        ahr_events.len()
    );

    // History total count should match AHR count
    let history_ahr_diff = (total as i64 - ahr_events.len() as i64).unsigned_abs() as usize;
    assert!(
        history_ahr_diff <= 2,
        "[{}] History total_count ({}) differs from AHR event count ({}) by {} (max tolerance: 2)",
        config.name,
        total,
        ahr_events.len(),
        history_ahr_diff,
    );

    // --- Cleanup ---

    drop(server);
    tracing::info!(
        "[{}] Session capture test completed -- all assertions passed",
        config.name
    );
    Ok(())
}

// ============================================================================
// Test Matrix: Individual Agent Tests
// ============================================================================

/// Session capture E2E test for Claude Code scenario.
///
/// Drives mock-agent through `claude_code_all_events.yaml`, verifying exact
/// event matching: 11 tool_use events (7 main + 3 sub-agent + 1 task),
/// thinking blocks, AHR persistence, and paginated history.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_claude_code() -> Result<()> {
    run_agent_session_capture(AgentTestConfig {
        name: "claude_code",
        scenario: "claude_code_all_events.yaml",
    })
    .await
}

/// Session capture E2E test for Codex scenario.
///
/// Drives mock-agent through `codex_all_events.yaml`, verifying exact
/// event matching: tool_use events, thinking blocks, sub-agent dispatch,
/// AHR persistence, and paginated history.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_codex() -> Result<()> {
    run_agent_session_capture(AgentTestConfig {
        name: "codex",
        scenario: "codex_all_events.yaml",
    })
    .await
}

/// Session capture E2E test for OpenCode scenario.
///
/// Drives mock-agent through `opencode_all_events.yaml`, verifying exact
/// event matching: tool_use events (no sub-agents, no thinking blocks),
/// AHR persistence, and paginated history.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_opencode() -> Result<()> {
    run_agent_session_capture(AgentTestConfig {
        name: "opencode",
        scenario: "opencode_all_events.yaml",
    })
    .await
}
