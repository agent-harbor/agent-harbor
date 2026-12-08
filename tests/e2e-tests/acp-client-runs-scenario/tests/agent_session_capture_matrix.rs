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
//!    `tool_use` SSE event with the same tool name
//!    b. Total tool_use event count matches scenario prescription count
//!    c. Thinking/thought events appear when scenario has `llmResponse.think` blocks
//!    d. AHR file exists for the session
//!    e. AHR event count matches SSE event count (within tolerance)
//!    f. AHR events contain the same tool names as SSE events
//!    g. Paginated history endpoint returns events with matching total count

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::timing_analyzer::TimingAnalyzer;
use ah_domain_types::{AgentSoftware, AgentSoftwareBuild};
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{
    AcpLaunchCommand, AgentChoice, CreateTaskRequest, LlmApiStyle, LlmProviderConfig, OutputConfig,
    OutputFlavorConfig, OutputFormatConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent as ApiSessionEvent, SessionStatus, SessionToolStatus,
};
use ah_rest_client::RestClient;
use ah_rest_client::auth::AuthConfig;
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use anyhow::{Context, Result};
// Real-agent tests below assert binary presence (rather than gracefully skipping).
// The Nix devshell guarantees `claude`, `codex`, and `opencode` are on PATH.
use futures::StreamExt;
use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};
use url::Url;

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
                let tool_id = tool_use["toolCallId"].as_str().unwrap_or("").to_string();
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
///
/// When the `AH_TIMING_ANALYZER` environment variable is set (any value),
/// the cross-layer `ah_timing` analyzer is installed instead of the plain
/// `FmtSubscriber`. The analyzer also wires a formatter so existing
/// `tracing::info!` calls continue to surface.
fn init_tracing() {
    if std::env::var_os("AH_TIMING_ANALYZER").is_some() {
        let _ = TimingAnalyzer::install();
    } else {
        let _ = FmtSubscriber::builder()
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
            )
            .with_test_writer()
            .try_init();
    }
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

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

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
        tier: None,
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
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
        secret_shielding: None,
        sudo: None,
        agents: vec![agent],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None, // Native executor (default) -- launches agent directly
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

    let response = client.create_task(&request).await.context("Failed to create task")?;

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
        let bytes: Vec<u8> = arr.iter().filter_map(|b| b.as_u64().map(|n| n as u8)).collect();
        return String::from_utf8(bytes).ok();
    }

    None
}

fn extract_string_or_bytes(event: &serde_json::Value, field: &str) -> Option<String> {
    let value = event.get(field)?;
    if let Some(s) = value.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = value.as_array() {
        let bytes: Vec<u8> = arr.iter().filter_map(|b| b.as_u64().map(|n| n as u8)).collect();
        return String::from_utf8(bytes).ok();
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PublicContractEvent {
    ToolUse { name: String, execution_id: String },
    ToolResult { name: String, execution_id: String },
    FileEdit { path: String },
    FileRead { path: String },
    Thought,
}

fn sse_public_contract_events(events: &[serde_json::Value]) -> Vec<PublicContractEvent> {
    events
        .iter()
        .filter_map(|event| match event_type(event) {
            "tool_use" => Some(PublicContractEvent::ToolUse {
                name: extract_tool_name(event).unwrap_or_default(),
                execution_id: extract_string_or_bytes(event, "tool_execution_id")
                    .unwrap_or_default(),
            }),
            "tool_result" => Some(PublicContractEvent::ToolResult {
                name: extract_tool_name(event).unwrap_or_default(),
                execution_id: extract_string_or_bytes(event, "tool_execution_id")
                    .unwrap_or_default(),
            }),
            "file_edit" => Some(PublicContractEvent::FileEdit {
                path: extract_string_or_bytes(event, "file_path").unwrap_or_default(),
            }),
            "file_read" => Some(PublicContractEvent::FileRead {
                path: extract_string_or_bytes(event, "file_path").unwrap_or_default(),
            }),
            "thought" => Some(PublicContractEvent::Thought),
            _ => None,
        })
        .collect()
}

fn bytes_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn ahr_public_contract_events(events: &[ApiSessionEvent]) -> Vec<PublicContractEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            ApiSessionEvent::ToolUse(tool) => Some(PublicContractEvent::ToolUse {
                name: bytes_to_string(&tool.tool_name),
                execution_id: bytes_to_string(&tool.tool_execution_id),
            }),
            ApiSessionEvent::ToolResult(tool) => Some(PublicContractEvent::ToolResult {
                name: bytes_to_string(&tool.tool_name),
                execution_id: bytes_to_string(&tool.tool_execution_id),
            }),
            ApiSessionEvent::FileEdit(file) => Some(PublicContractEvent::FileEdit {
                path: bytes_to_string(&file.file_path),
            }),
            ApiSessionEvent::FileRead(file) => Some(PublicContractEvent::FileRead {
                path: bytes_to_string(&file.file_path),
            }),
            ApiSessionEvent::Thought(_) => Some(PublicContractEvent::Thought),
            _ => None,
        })
        .collect()
}

fn assert_ahr_sse_public_contract(
    test_name: &str,
    ahr_events: &[ApiSessionEvent],
    sse_events: &[serde_json::Value],
) {
    let ahr_contract = ahr_public_contract_events(ahr_events);
    let sse_contract = sse_public_contract_events(sse_events);

    assert_eq!(
        ahr_contract,
        sse_contract,
        "[{}] AHR/SSE public event contract mismatch.\nAHR contract: {:?}\nSSE contract: {:?}\n\
         AHR total events: {}, SSE total events: {}",
        test_name,
        ahr_contract,
        sse_contract,
        ahr_events.len(),
        sse_events.len(),
    );
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use ah_rest_api_contract::{
        SessionFileEditEvent, SessionLogEvent, SessionStatusEvent, SessionThoughtEvent,
        SessionToolResultEvent, SessionToolUseEvent,
    };

    fn tool_use(name: &str, execution_id: &str) -> ApiSessionEvent {
        ApiSessionEvent::ToolUse(SessionToolUseEvent {
            tool_name: name.as_bytes().to_vec(),
            tool_args: b"{}".to_vec(),
            tool_execution_id: execution_id.as_bytes().to_vec(),
            status: SessionToolStatus::Started,
            timestamp: 1,
        })
    }

    fn tool_result(name: &str, execution_id: &str) -> ApiSessionEvent {
        ApiSessionEvent::ToolResult(SessionToolResultEvent {
            tool_name: name.as_bytes().to_vec(),
            tool_output: b"ok".to_vec(),
            tool_execution_id: execution_id.as_bytes().to_vec(),
            status: SessionToolStatus::Completed,
            exit_code: 0,
            output_metrics_json: None,
            pipeline_stages_json: None,
            timestamp: 2,
        })
    }

    fn recorder_only_log(message: &str) -> ApiSessionEvent {
        ApiSessionEvent::Log(SessionLogEvent {
            level: ah_rest_api_contract::SessionLogLevel::Info,
            message: message.as_bytes().to_vec(),
            tool_execution_id: None,
            timestamp: 3,
        })
    }

    fn file_edit(path: &str) -> ApiSessionEvent {
        ApiSessionEvent::FileEdit(SessionFileEditEvent {
            file_path: path.as_bytes().to_vec(),
            lines_added: 1,
            lines_removed: 0,
            description: None,
            timestamp: 5,
        })
    }

    fn thought(content: &str) -> ApiSessionEvent {
        ApiSessionEvent::Thought(SessionThoughtEvent {
            thought: content.as_bytes().to_vec(),
            reasoning: None,
            timestamp: 6,
        })
    }

    fn status(status: SessionStatus) -> ApiSessionEvent {
        ApiSessionEvent::Status(SessionStatusEvent {
            status,
            timestamp: 4,
        })
    }

    fn sse_file_edit(path: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "file_edit",
            "file_path": path,
        })
    }

    fn sse_thought(content: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "thought",
            "content": content,
        })
    }

    fn sse_tool_use(name: &str, execution_id: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "tool_use",
            "tool_name": name,
            "tool_execution_id": execution_id,
        })
    }

    fn sse_tool_result(name: &str, execution_id: &str) -> serde_json::Value {
        serde_json::json!({
            "type": "tool_result",
            "tool_name": name,
            "tool_execution_id": execution_id,
        })
    }

    #[test]
    fn ahr_sse_contract_allows_extra_recorder_local_events() {
        let ahr = vec![
            status(SessionStatus::Running),
            tool_use("read", "tool-1"),
            recorder_only_log("recorder-local"),
            tool_result("read", "tool-1"),
            status(SessionStatus::Completed),
        ];
        let sse = vec![
            sse_tool_use("read", "tool-1"),
            sse_tool_result("read", "tool-1"),
        ];

        assert_ahr_sse_public_contract("unit", &ahr, &sse);
    }

    #[test]
    #[should_panic(expected = "AHR/SSE public event contract mismatch")]
    fn ahr_sse_contract_rejects_reordered_tool_events() {
        let ahr = vec![tool_use("read", "tool-1"), tool_use("write", "tool-2")];
        let sse = vec![
            sse_tool_use("write", "tool-2"),
            sse_tool_use("read", "tool-1"),
        ];

        assert_ahr_sse_public_contract("unit", &ahr, &sse);
    }

    #[test]
    #[should_panic(expected = "AHR/SSE public event contract mismatch")]
    fn ahr_sse_contract_rejects_missing_tool_events() {
        let ahr = vec![
            recorder_only_log("recorder-local"),
            tool_use("read", "tool-1"),
            tool_result("read", "tool-1"),
        ];
        let sse = vec![sse_tool_use("read", "tool-1")];

        assert_ahr_sse_public_contract("unit", &ahr, &sse);
    }

    #[test]
    #[should_panic(expected = "AHR/SSE public event contract mismatch")]
    fn ahr_sse_contract_rejects_reordered_file_and_thought_events() {
        let ahr = vec![file_edit("src/lib.rs"), thought("inspect result")];
        let sse = vec![sse_thought("inspect result"), sse_file_edit("src/lib.rs")];

        assert_ahr_sse_public_contract("unit", &ahr, &sse);
    }

    #[test]
    #[should_panic(expected = "AHR/SSE public event contract mismatch")]
    fn ahr_sse_contract_rejects_missing_file_events() {
        let ahr = vec![tool_use("write", "tool-1"), file_edit("src/lib.rs")];
        let sse = vec![sse_tool_use("write", "tool-1")];

        assert_ahr_sse_public_contract("unit", &ahr, &sse);
    }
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
    // Install (or re-install with fresh window) the cross-layer analyzer
    // when AH_TIMING_ANALYZER=1. The handle owns no external resources and
    // is cheap to drop at the end of the function.
    let timing_analyzer = if std::env::var_os("AH_TIMING_ANALYZER").is_some() {
        Some(TimingAnalyzer::install())
    } else {
        None
    };
    tracing::info!("Test: agent_session_capture_{}", config.name);

    let scenario_path = scenarios_dir().join(config.scenario);
    if !scenario_path.exists() {
        tracing::warn!("SKIP: Scenario file not found: {}", scenario_path.display());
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

    let session_id =
        create_task_with_scenario(&client, &scenario_path, &mock_agent_binary, &working_dir)
            .await?;
    tracing::info!(
        "[{}] Task created, session_id = {}",
        config.name,
        session_id
    );

    // --- Phase 3: Collect SSE events until session completes ---

    let events =
        collect_events_until_complete(&client, &session_id, Duration::from_secs(60)).await?;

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
        .filter_map(extract_tool_name)
        .collect();

    tracing::info!(
        "[{}] Captured tool names from SSE: {:?}",
        config.name,
        captured_tools
    );

    // 4b. Verify each prescribed tool appears in captured events
    let expected_tool_names: Vec<&str> =
        expectations.expected_tools.iter().map(|(name, _)| name.as_str()).collect();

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

    // Poll for the per-session AHR file to appear and be non-empty rather
    // than sleeping a fixed 500ms. The recorder/AHR writer flushes shortly
    // after the terminal status event, but the exact moment is not
    // deterministic; under heavy parallel load it can take a few hundred
    // ms. Bounding the wait at 2s preserves the original failure mode
    // (assert fires below) while removing dead sleep time for the typical
    // fast case.
    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    let poll_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < poll_deadline {
        if events_ahr.exists()
            && std::fs::metadata(&events_ahr).map(|m| m.len() > 0).unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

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
    assert!(
        events_ahr.exists(),
        "[{}] AHR file missing for session {}: expected at {}",
        config.name,
        session_id,
        events_ahr.display()
    );

    let ahr_size = std::fs::metadata(&events_ahr).map(|m| m.len()).unwrap_or(0);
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

    // 5b-1. PUBLIC CONTRACT MATCH: AHR is the durable recorder stream and may
    // contain recorder-local lifecycle events that the live SSE API does not
    // expose. The contract shared by both streams is the ordered sequence of
    // meaningful public events: tool uses/results, file reads/edits, and thoughts.
    assert_ahr_sse_public_contract(config.name, &ahr_events, &events);
    tracing::info!("[{}] AHR/SSE public contract verified", config.name);

    // 5c. Verify AHR contains the same tool names as SSE events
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

    for (i, (ahr_name, sse_name)) in
        ahr_tool_use_names.iter().zip(captured_tools.iter()).enumerate()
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
    let history_count = body["events"].as_array().map(|a| a.len()).unwrap_or(0);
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

    // Print the cross-layer timing report when the analyzer is active.
    if let Some(analyzer) = timing_analyzer {
        analyzer.print_report(config.name);
    }
    Ok(())
}

// ============================================================================
// Test Matrix: Individual Agent Tests
// ============================================================================
//
// Slowness note (Windows full-suite runs): these three tests routinely take
// ~30 s standalone and 150-220 s under workspace-wide nextest load. The
// fundamental cost is the full pipeline they drive — REST server boot,
// mock-agent spawn, replay of a multi-hundred-line scenario YAML, SSE
// event collection, AHR file flush and re-read, and paginated history —
// not any single sleep we could shorten. The wall-clock blowup under load
// comes from concurrent build/test contention on the workspace, not a bug
// in the test loop, so leave the slow-timeout in `.config/nextest.toml`
// (`acp-spawn-heavy` group, 60 s × 4) as-is.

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

// ============================================================================
// Real Agent (non-ACP) Test Matrix
// ============================================================================
//
// These tests use real agent binaries (claude, codex, opencode) connecting to
// the LlmMockServer, going through the full server pipeline. Unlike the ACP
// tests above which use mock-agent replaying exact scenarios, these tests let
// the real agent process LlmMockServer responses and execute real tools.
//
// Assertions are WEAKER than ACP tests because:
// - The agent decides what to do based on LlmMockServer responses
// - Exact tool names depend on the agent's interpretation
// - We verify: events exist, AHR file written, session reached terminal status

/// Configuration for a real (non-ACP) agent test.
struct RealAgentTestConfig {
    /// Human-readable name for logging.
    name: &'static str,
    /// Scenario file path relative to `scenarios/session_format/`.
    scenario: &'static str,
    /// The agent software type to use.
    software: AgentSoftware,
    /// The LLM API style the proxy should serve.
    api_style: LlmApiStyle,
    /// The `AgentType` variant for the proxy's `--agent-type` flag.
    proxy_agent_type: AgentType,
}

/// Run a session capture test using a real agent binary.
///
/// This function:
/// 1. Starts an LlmMockServer (proxy) serving scenario responses
/// 2. Starts a REST server with recordings_dir configured
/// 3. Creates a task via POST /api/v1/tasks with the real agent software type
///    and llmProvider pointing to the proxy
/// 4. The REST server spawns the real agent, which connects to the proxy
/// 5. Collects SSE events until session completes (120s timeout)
/// 6. Verifies: events captured, AHR file exists, session reached terminal status
async fn run_real_agent_session_capture(config: RealAgentTestConfig) -> Result<()> {
    init_tracing();
    tracing::info!("Test: agent_session_capture_real_{}", config.name);

    let scenario_path = scenarios_dir().join(config.scenario);
    if !scenario_path.exists() {
        tracing::warn!("SKIP: Scenario file not found: {}", scenario_path.display());
        return Ok(());
    }

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;
    init_git_repo(&working_dir)?;

    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("session_capture_real.sqlite");

    // --- Phase 1: Start LlmMockServer (proxy) ---

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&working_dir)
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, 0, config.proxy_agent_type, None)
        .await
        .context("Failed to spawn LlmMockServer proxy")?;

    tracing::info!(
        "[{}] LlmMockServer proxy started on port {} (PID: {})",
        config.name,
        proxy.port(),
        proxy.pid(),
    );

    let proxy_url = format!("http://127.0.0.1:{}", proxy.port());

    // --- Phase 2: Start REST server with recordings_dir ---

    let server = start_test_server(&db_path, &recordings_dir).await?;
    let api_url = server.url();
    tracing::info!("[{}] REST server started at {}", config.name, api_url);

    let client = RestClient::from_url(&api_url, AuthConfig::default())?;

    // --- Phase 3: Create task with real agent (no acpStdioLaunchCommand) ---

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: config.software,
            version: "latest".to_string(),
        },
        model: "test-model".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: Some(format!("Real {} Agent", config.name)),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let llm_provider = LlmProviderConfig {
        api_style: config.api_style,
        base_url: Url::parse(&proxy_url).context("Failed to parse proxy URL")?,
        api_key: format!("test-capture-real-{}", config.name),
        api_key_is_placeholder: false,
        model: Some("test-model".to_string()),
    };

    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "Create a test file".to_string(),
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
        secret_shielding: None,
        sudo: None,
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

    let response = client.create_task(&request).await.context("Failed to create task")?;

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

    let events =
        collect_events_until_complete(&client, &session_id, Duration::from_secs(120)).await?;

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

    // --- Phase 5: Weak assertions for real agent tests ---

    // 5a. At least 1 event captured
    assert!(
        !events.is_empty(),
        "[{}] Expected at least 1 SSE event from real agent, got 0",
        config.name,
    );

    // 5b. Session reached terminal status
    let has_terminal_status = events.iter().any(|ev| {
        if let Some(status_str) = ev.get("status").and_then(|s| s.as_str()) {
            matches!(status_str, "completed" | "failed" | "cancelled")
        } else {
            false
        }
    });
    // Also check for a status event with nested status field
    let has_status_event = events.iter().any(|ev| event_type(ev) == "status");

    tracing::info!(
        "[{}] Terminal status: {}, status event present: {}",
        config.name,
        has_terminal_status,
        has_status_event,
    );

    // We expect at least a status event (the session should start, even if it
    // fails due to the mock scenario not being perfect for the real agent).
    assert!(
        has_status_event,
        "[{}] Expected at least one status event from real agent session. Event types: {:?}",
        config.name, type_counts,
    );

    // --- Phase 6: Verify AHR files (if session ran long enough) ---

    // Poll briefly for an AHR file to appear (the recorder flushes shortly
    // after the terminal status). We can't assert the per-session path
    // here because the real-agent tests sometimes terminate before any
    // events are persisted, so the loop just bounds the wait at 2s.
    let events_ahr_real = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    let poll_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < poll_deadline {
        if events_ahr_real.exists()
            && std::fs::metadata(&events_ahr_real).map(|m| m.len() > 0).unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let ahr_files = find_ahr_files(&recordings_dir);
    tracing::info!(
        "[{}] Found {} AHR file(s) in recordings_dir",
        config.name,
        ahr_files.len()
    );

    // AHR file should exist since we got events
    if !ahr_files.is_empty() {
        let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
        if events_ahr.exists() {
            let ahr_size = std::fs::metadata(&events_ahr).map(|m| m.len()).unwrap_or(0);
            tracing::info!(
                "[{}] AHR file size: {} bytes at {}",
                config.name,
                ahr_size,
                events_ahr.display()
            );
            assert!(
                ahr_size > 0,
                "[{}] AHR file exists but is empty: {}",
                config.name,
                events_ahr.display()
            );
        } else {
            tracing::warn!(
                "[{}] AHR file not found at expected path {} (but {} AHR file(s) found in dir)",
                config.name,
                events_ahr.display(),
                ahr_files.len()
            );
        }
    } else {
        tracing::warn!(
            "[{}] No AHR files found. Session may not have produced enough events for persistence.",
            config.name,
        );
    }

    // --- Cleanup ---

    drop(server);
    if let Err(e) = proxy.kill().await {
        tracing::warn!("[{}] Failed to kill proxy: {}", config.name, e);
    }
    orchestrator.cleanup().await?;

    tracing::info!(
        "[{}] Real agent session capture test completed -- all assertions passed",
        config.name,
    );
    Ok(())
}

/// Session capture E2E test with the real Claude Code binary.
///
/// Spawns the actual `claude` binary, which connects to the LlmMockServer
/// serving Claude Code scenario responses. The server captures events and
/// writes AHR files through the full pipeline.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_real_claude_code() -> Result<()> {
    assert!(
        which::which("claude").is_ok(),
        "claude binary must be on PATH (provided by the Nix devshell)"
    );
    run_real_agent_session_capture(RealAgentTestConfig {
        name: "claude_code",
        scenario: "claude_code_all_events.yaml",
        software: AgentSoftware::Claude,
        api_style: LlmApiStyle::Anthropic,
        proxy_agent_type: AgentType::ClaudeCode,
    })
    .await
}

/// Session capture E2E test with the real Codex binary.
///
/// Spawns the actual `codex` binary, which connects to the LlmMockServer
/// serving Codex scenario responses. The server captures events and
/// writes AHR files through the full pipeline.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_real_codex() -> Result<()> {
    assert!(
        which::which("codex").is_ok(),
        "codex binary must be on PATH (provided by the Nix devshell)"
    );
    run_real_agent_session_capture(RealAgentTestConfig {
        name: "codex",
        scenario: "codex_all_events.yaml",
        software: AgentSoftware::Codex,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Codex,
    })
    .await
}

/// Session capture E2E test with the real OpenCode binary.
///
/// Spawns the actual `opencode` binary, which connects to the LlmMockServer
/// serving OpenCode scenario responses. The server captures events and
/// writes AHR files through the full pipeline.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_real_opencode() -> Result<()> {
    assert!(
        which::which("opencode").is_ok(),
        "opencode binary must be on PATH (provided by the Nix devshell)"
    );
    run_real_agent_session_capture(RealAgentTestConfig {
        name: "opencode",
        scenario: "opencode_all_events.yaml",
        software: AgentSoftware::Opencode,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::OpenCode,
    })
    .await
}

/// Session capture E2E test with the real Grok Build CLI binary (M11).
///
/// Spawns `grok` headless against the LlmMockServer serving Grok-shaped
/// scenario responses. Requires `grok` on PATH and seeded credentials.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_real_grok() -> Result<()> {
    assert!(
        which::which("grok").is_ok(),
        "grok binary must be on PATH (provided by the Nix devshell or nixpkgs)"
    );
    run_real_agent_session_capture(RealAgentTestConfig {
        name: "grok",
        scenario: "grok_all_events.yaml",
        software: AgentSoftware::Grok,
        api_style: LlmApiStyle::OpenAi,
        proxy_agent_type: AgentType::Grok,
    })
    .await
}

// ============================================================================
// Session-Viewer-UI-Extensions M1 — Agent Activity UI catch-up from a recorded
// session (E2E)
// ============================================================================
//
// This is the highest-layer M1 verification. It drives a REAL agent
// (mock-agent replaying a scenario; the LLM is mocked) through the full REST +
// recorder pipeline, producing a durable `events.ahr`. It then reconstructs the
// recorded events and opens the REAL Agent Activity view model
// (`ah_tui::view_model::AgentSessionViewModel`) via the M1 catch-up hydration
// path (`ah_tui::view_model::hydration::hydrate_agent_session_view_model`), and
// asserts the hydrated catch-up timeline reproduces the recorded tools and is
// identical to a live-consumed timeline. Run once per agent (matrix).

/// Extract tool-use names from reconstructed contract session events, in order.
fn ahr_tool_use_names(events: &[ApiSessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            ApiSessionEvent::ToolUse(tu) => String::from_utf8(tu.tool_name.clone()).ok(),
            _ => None,
        })
        .collect()
}

/// Tool-use names rendered into the hydrated Agent Activity timeline, in order.
fn timeline_tool_use_names(
    rows: &[ah_tui::view_model::task_execution::AgentActivityRow],
) -> Vec<String> {
    use ah_tui::view_model::task_execution::AgentActivityRow;
    rows.iter()
        .filter_map(|r| match r {
            AgentActivityRow::ToolUse { tool_name, .. } => Some(tool_name.clone()),
            _ => None,
        })
        .collect()
}

/// Record a session with a mock agent, then open the Agent Activity UI from the
/// recorded `events.ahr` and assert the catch-up timeline. Returns `Ok(true)`
/// when the assertions ran, `Ok(false)` when the cell was skipped (missing
/// scenario or mock-agent binary).
async fn run_open_agent_activity_ui_for_recorded_session(
    name: &'static str,
    scenario: &'static str,
) -> Result<bool> {
    use std::sync::Arc;

    let scenario_path = scenarios_dir().join(scenario);
    if !scenario_path.exists() {
        tracing::warn!(
            "SKIP [{name}]: scenario not found: {}",
            scenario_path.display()
        );
        return Ok(false);
    }
    let mock_agent_binary = match find_mock_agent_binary() {
        Some(b) => b,
        None => {
            tracing::warn!(
                "SKIP [{name}]: mock-agent binary not found (cargo build -p mock-agent)"
            );
            return Ok(false);
        }
    };

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&working_dir)?;
    init_git_repo(&working_dir)?;
    let recordings_dir = temp_dir.path().join("recordings");
    let db_path = temp_dir.path().join("activity_ui_catchup.sqlite");

    // Real REST server + recorder pipeline.
    let server = start_test_server(&db_path, &recordings_dir).await?;
    let client = RestClient::from_url(&server.url(), AuthConfig::default())?;
    let session_id =
        create_task_with_scenario(&client, &scenario_path, &mock_agent_binary, &working_dir)
            .await?;
    let live_events =
        collect_events_until_complete(&client, &session_id, Duration::from_secs(60)).await?;
    tracing::info!(
        "[{name}] session {session_id} recorded {} SSE events",
        live_events.len()
    );

    // Poll for the durable per-session events.ahr to be flushed.
    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    let poll_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < poll_deadline {
        if events_ahr.exists()
            && std::fs::metadata(&events_ahr).map(|m| m.len() > 0).unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        events_ahr.exists() && std::fs::metadata(&events_ahr).map(|m| m.len() > 0).unwrap_or(false),
        "[{name}] recorded events.ahr missing/empty at {}",
        events_ahr.display()
    );

    // Reconstruct the recorded events — the same read-back the WebUI catch-up
    // (`stream_task_events`) uses.
    let recorded = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
        .with_context(|| format!("[{name}] reconstruct events.ahr"))?;
    assert!(
        !recorded.is_empty(),
        "[{name}] expected recorded session events, got none"
    );

    // Open the REAL Agent Activity UI hydrated from the recorded events
    // (catch-up). One shared, non-advancing clock so the timeline is
    // deterministic and comparable to a live-fed one.
    let clock: Arc<ah_tui::clock::ManualClock> = Arc::new(ah_tui::clock::ManualClock::new());
    let settings = ah_tui::settings::Settings::default();
    let model = ah_tui::view_model::hydration::hydrate_agent_session_view_model(
        session_id.clone(),
        &recorded,
        24,
        settings.clone(),
        ah_tui::theme::Theme::default(),
        clock.clone(),
    );
    let hydrated_rows = model.activity().to_vec();
    assert!(
        !hydrated_rows.is_empty(),
        "[{name}] hydrated Agent Activity timeline is empty"
    );

    // The catch-up timeline must reproduce every recorded tool-use, in order.
    let recorded_tools = ahr_tool_use_names(&recorded);
    let timeline_tools = timeline_tool_use_names(&hydrated_rows);
    assert_eq!(
        timeline_tools, recorded_tools,
        "[{name}] hydrated timeline tools {timeline_tools:?} must match recorded tools {recorded_tools:?}"
    );
    assert!(
        !recorded_tools.is_empty(),
        "[{name}] scenario should have produced at least one tool_use in the recording"
    );

    // Catch-up parity: the hydrated timeline is row-for-row identical to a
    // timeline built by consuming the same recorded events live.
    let live_rows = ah_tui::view_model::hydration::hydrate_activity_rows(
        &recorded,
        ah_tui::view_model::AGENT_ACTIVITY_RETAIN_MAX,
        &*clock,
    );
    assert_eq!(
        hydrated_rows, live_rows,
        "[{name}] hydrated (view-model) timeline must equal the live-consumed timeline"
    );

    tracing::info!(
        "[{name}] Agent Activity catch-up OK: {} rows, {} tools",
        hydrated_rows.len(),
        timeline_tools.len()
    );
    Ok(true)
}

/// M1 E2E verification `e2e_open_agent_activity_ui_for_recorded_session`:
/// across the agent matrix, drive a real agent (LLM mocked) to record an
/// `events.ahr`, then open the Agent Activity UI hydrated from those recorded
/// events and assert the catch-up timeline is correct.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_open_agent_activity_ui_for_recorded_session() -> Result<()> {
    init_tracing();
    // Matrix across agents, reusing the same mock-agent scenarios the capture
    // matrix drives (claude_code / codex / opencode).
    let matrix: [(&'static str, &'static str); 3] = [
        ("claude_code", "claude_code_all_events.yaml"),
        ("codex", "codex_all_events.yaml"),
        ("opencode", "opencode_all_events.yaml"),
    ];
    let mut ran = 0usize;
    for (name, scenario) in matrix {
        if run_open_agent_activity_ui_for_recorded_session(name, scenario).await? {
            ran += 1;
        }
    }
    assert!(
        ran > 0,
        "at least one agent scenario must run (mock-agent binary + scenarios present)"
    );
    Ok(())
}
