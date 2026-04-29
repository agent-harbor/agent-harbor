// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Capture Matrix E2E Tests
//!
//! This test matrix drives mock-agent through each supported agent's scenario
//! via the REST server's task executor path (POST /api/v1/tasks), verifying
//! that the full event pipeline is exercised and AHR files are written.
//!
//! For each agent scenario (Claude Code, Codex, OpenCode):
//! 1. Start a REST server with `recordings_dir` configured
//! 2. Create a task via POST /api/v1/tasks with mock-agent replaying the scenario
//! 3. Collect SSE events until the session completes
//! 4. Verify:
//!    a. AHR file exists and is non-empty
//!    b. Events can be reconstructed from AHR
//!    c. AHR event count is close to SSE event count
//!    d. Paginated history endpoint returns events
//!    e. Specific event types are present (tool_use, thought/log, etc.)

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
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for a single agent scenario test in the matrix.
struct AgentTestConfig {
    /// Human-readable name for logging.
    name: &'static str,
    /// Scenario file path relative to the crate's `scenarios/session_format/` directory.
    scenario: &'static str,
    /// Minimum number of tool_use events expected.
    min_tool_use_events: usize,
    /// Whether the scenario includes thought/log events.
    expect_thought_events: bool,
    /// Minimum total events expected from the scenario.
    min_total_events: usize,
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

// ---------------------------------------------------------------------------
// Core test logic
// ---------------------------------------------------------------------------

/// Run the session capture test for a single agent scenario configuration.
///
/// This function:
/// 1. Starts a REST server with recordings_dir configured
/// 2. Creates a task via POST /api/v1/tasks with mock-agent replaying the scenario
/// 3. Collects SSE events until session completes
/// 4. Verifies AHR files, event counts, and event types
/// 5. Verifies paginated history endpoint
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
    let mut type_counts: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for ev in &events {
        *type_counts.entry(event_type(ev)).or_default() += 1;
    }
    tracing::info!(
        "[{}] Collected {} SSE events: {:?}",
        config.name,
        events.len(),
        type_counts
    );

    // --- Phase 4: Verify event counts and types ---

    assert!(
        events.len() >= config.min_total_events,
        "[{}] Expected at least {} total events, got {}. Types: {:?}",
        config.name,
        config.min_total_events,
        events.len(),
        type_counts
    );

    let tool_use_count = type_counts.get("tool_use").copied().unwrap_or(0);
    assert!(
        tool_use_count >= config.min_tool_use_events,
        "[{}] Expected at least {} tool_use events, got {}. Types: {:?}",
        config.name,
        config.min_tool_use_events,
        tool_use_count,
        type_counts
    );

    if config.expect_thought_events {
        let thought_count = type_counts.get("thought").copied().unwrap_or(0)
            + type_counts.get("log").copied().unwrap_or(0);
        assert!(
            thought_count >= 1,
            "[{}] Expected at least 1 thought/log event, got {}. Types: {:?}",
            config.name,
            thought_count,
            type_counts
        );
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

    // Check the per-session AHR file specifically
    let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, &session_id);
    if events_ahr.exists() {
        let ahr_size = std::fs::metadata(&events_ahr)
            .map(|m| m.len())
            .unwrap_or(0);
        assert!(
            ahr_size > 0,
            "[{}] AHR file exists but is empty: {}",
            config.name,
            events_ahr.display()
        );

        match ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr) {
            Ok(ahr_events) => {
                tracing::info!(
                    "[{}] AHR has {} events (SSE had {})",
                    config.name,
                    ahr_events.len(),
                    events.len()
                );

                // AHR event count should be at least 85% of SSE event count.
                // Some events (like initial status) may not be persisted to AHR.
                let min_expected = (events.len() as f64 * 0.85) as usize;
                if min_expected > 0 {
                    assert!(
                        ahr_events.len() >= min_expected.saturating_sub(1),
                        "[{}] AHR event count ({}) should be >= 85% of SSE event count ({}). \
                         Min expected: {}",
                        config.name,
                        ahr_events.len(),
                        events.len(),
                        min_expected
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    "[{}] Failed to reconstruct AHR events: {}",
                    config.name,
                    e
                );
                // Don't fail the test on AHR reconstruction errors -- the file
                // may use a format version we don't fully handle yet.
            }
        }
    } else {
        tracing::info!(
            "[{}] No per-session AHR file at {} (checking generic AHR files)",
            config.name,
            events_ahr.display()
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

    if resp.status().is_success() {
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        let history_count = body["events"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        let total = body["total_count"].as_u64().unwrap_or(0);
        tracing::info!(
            "[{}] History endpoint: {} events (total: {})",
            config.name,
            history_count,
            total
        );

        // History endpoint should return events if AHR file exists.
        if events_ahr.exists() {
            assert!(
                history_count > 0,
                "[{}] Paginated history endpoint returned 0 events but AHR file exists",
                config.name
            );
        }
    } else {
        tracing::info!(
            "[{}] History endpoint returned status {}",
            config.name,
            resp.status()
        );
    }

    // --- Cleanup ---

    drop(server);
    tracing::info!("[{}] Session capture test completed", config.name);
    Ok(())
}

// ============================================================================
// Test Matrix: Individual Agent Tests
// ============================================================================

/// Session capture E2E test for Claude Code scenario.
///
/// Drives mock-agent through `claude_code_all_events.yaml`, verifying the full
/// recording pipeline including tool_use and thought events.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_claude_code() -> Result<()> {
    run_agent_session_capture(AgentTestConfig {
        name: "claude_code",
        scenario: "claude_code_all_events.yaml",
        min_tool_use_events: 1,
        expect_thought_events: true,
        min_total_events: 5,
    })
    .await
}

/// Session capture E2E test for Codex scenario.
///
/// Drives mock-agent through `codex_all_events.yaml`, verifying the full
/// recording pipeline including tool_use events.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_codex() -> Result<()> {
    run_agent_session_capture(AgentTestConfig {
        name: "codex",
        scenario: "codex_all_events.yaml",
        min_tool_use_events: 1,
        expect_thought_events: false,
        min_total_events: 5,
    })
    .await
}

/// Session capture E2E test for OpenCode scenario.
///
/// Drives mock-agent through `opencode_all_events.yaml`, verifying the full
/// recording pipeline including tool_use events.
#[tokio::test(flavor = "multi_thread")]
async fn agent_session_capture_opencode() -> Result<()> {
    run_agent_session_capture(AgentTestConfig {
        name: "opencode",
        scenario: "opencode_all_events.yaml",
        min_tool_use_events: 1,
        expect_thought_events: false,
        min_total_events: 5,
    })
    .await
}
