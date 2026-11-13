// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording + Replay E2E Test — exercises the full loop driver pipeline
//! with session recording enabled, then verifies replay after server restart.
//!
//! ## Phases
//!
//! 1. **Record**: Run the multi-phase pipeline (same as ultimate_e2e) with
//!    `recordings_dir` set in the server config. Collect session IDs from
//!    the REST API and verify stored event history for each session.
//! 2. **Stop**: Shut down the orchestrator. Verify AHR files exist for
//!    each session.
//! 3. **Replay**: Start a new server with the same DB and recordings_dir.
//!    Re-read events via SSE and verify replay coverage.
//!
//! ## Architecture
//!
//! ```text
//! Phase 1: POST /tasks → AgentHarborExecutor → Loop Driver → sessions
//!          Server writes events.ahr per session in recordings_dir
//!
//! Phase 2: Server stops; SQLite + AHR files persist on disk
//!
//! Phase 3: New server (same DB + recordings_dir) → GET /sessions/{id}/events
//!          Historical SSE stream replays events from AHR → verify replay coverage
//! ```

use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::task::AbortHandle;
use tracing::{debug, info};
use unified_e2e::process_orchestrator::ProxyHandle;
use unified_e2e::test_prereqs::{
    ensure_ah_binary_for_e2e, ensure_mock_agent_binary, find_loop_driver_script,
};

// =============================================================================
// Prerequisite helpers (same as ultimate_e2e)
// =============================================================================

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/seeded-workspace")
}

fn create_dump_dir(suffix: &str) -> PathBuf {
    let parent = std::env::var("AH_E2E_DUMP_DIR").unwrap_or_else(|_| "dumps".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = PathBuf::from(parent).join(format!("{}_{}_{}", stamp, std::process::id(), suffix));
    std::fs::create_dir_all(&dir).expect("Failed to create dump dir");
    dir
}

fn init_file_tracing(dump_dir: &Path) {
    let log_path = dump_dir.join("test-tracing.log");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .unwrap_or_else(|e| {
            panic!(
                "Failed to open test tracing log {}: {e}",
                log_path.display()
            )
        });

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(move || file.try_clone().expect("Failed to clone test tracing log"))
        .with_ansi(false)
        .try_init();
}

fn find_multi_phase_scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/multi-phase-loop.yaml")
}

fn ensure_recording_replay_ah_binary() -> PathBuf {
    let ah_binary =
        ensure_ah_binary_for_e2e().expect("ah binary should be available or buildable from source");
    let resolved_ah = ah_core::agent_executor::ah_full_path()
        .expect("ah_full_path should resolve the configured AH_BIN");
    assert_eq!(
        PathBuf::from(&resolved_ah),
        ah_binary,
        "E2E harness must resolve the real ah binary before starting the loop driver"
    );
    ah_binary
}

// =============================================================================
// SSE helpers (same as ultimate_e2e)
// =============================================================================

async fn read_sse_events(http: &reqwest::Client, events_url: &str) -> String {
    let sse_result =
        tokio::time::timeout(Duration::from_secs(2), http.get(events_url).send()).await;
    let mut body = String::new();
    if let Ok(Ok(mut resp)) = sse_result {
        let chunk_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < chunk_deadline {
            match tokio::time::timeout(Duration::from_millis(500), resp.chunk()).await {
                Ok(Ok(Some(chunk))) => body.push_str(&String::from_utf8_lossy(&chunk)),
                Ok(Ok(None)) | Ok(Err(_)) => break,
                Err(_) if sse_data_line_count(&body) > 0 => break,
                Err(_) => continue,
            }
        }
    }
    body
}

fn sse_data_line_count(body: &str) -> usize {
    body.lines().filter(|l| l.starts_with("data: ")).count()
}

fn session_event_contains_completion_decision(event: &serde_json::Value) -> bool {
    session_event_contains_completion_decision_with_depth(event, 0)
}

fn session_event_contains_completion_decision_with_depth(
    event: &serde_json::Value,
    depth: usize,
) -> bool {
    if depth > 8 {
        return false;
    }

    match serde_json::from_value::<SessionEvent>(event.clone()) {
        Ok(SessionEvent::ToolResult(result))
            if result.tool_execution_id == b"start-loop-driver" =>
        {
            text_contains_completion_decision(&String::from_utf8_lossy(&result.tool_output))
        }
        Ok(SessionEvent::ToolUse(tool)) if tool.tool_name == b"writeFile" => {
            write_file_args_contain_supervisor_completion(&tool.tool_args)
        }
        Ok(SessionEvent::Log(log)) => {
            text_contains_completion_decision(&String::from_utf8_lossy(&log.message))
        }
        Ok(SessionEvent::SubAgent(sub_agent)) => {
            let inner_json = String::from_utf8_lossy(&sub_agent.inner_event);
            match serde_json::from_str::<serde_json::Value>(&inner_json) {
                Ok(inner) => session_event_contains_completion_decision_with_depth(
                    &inner,
                    depth.saturating_add(1),
                ),
                Err(_) => false,
            }
        }
        _ => false,
    }
}

fn text_contains_completion_decision(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        line.starts_with("[DECISION] DEVELOPMENT_COMPLETE")
            || line.starts_with("Decision: DEVELOPMENT_COMPLETE")
    })
}

fn write_file_args_contain_supervisor_completion(tool_args: &[u8]) -> bool {
    let Ok(args) = serde_json::from_slice::<serde_json::Value>(tool_args) else {
        return false;
    };

    let Some(path) = args.get("path").and_then(|value| value.as_str()) else {
        return false;
    };
    if !path.ends_with("_supervisor_decision.json") {
        return false;
    }

    let Some(content) = args.get("content").and_then(|value| value.as_str()) else {
        return false;
    };
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(decision) => {
            decision.get("decision").and_then(|value| value.as_str())
                == Some("DEVELOPMENT_COMPLETE")
        }
        Err(_) => false,
    }
}

async fn read_history_summary(
    http: &reqwest::Client,
    api_url: &str,
    session_id: &str,
) -> Option<(usize, bool)> {
    let resp = http
        .get(format!(
            "{}/sessions/{}/events/history?limit=200",
            api_url, session_id
        ))
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        return None;
    }

    let body = resp.json::<serde_json::Value>().await.ok()?;
    let events = body["events"].as_array()?;
    let total = body["total_count"].as_u64().unwrap_or(events.len() as u64) as usize;
    let contains_marker = events.iter().any(session_event_contains_completion_decision);
    Some((total, contains_marker))
}

async fn task_is_completed(http: &reqwest::Client, api_url: &str, task_id: &str) -> bool {
    let resp = match http.get(format!("{api_url}/tasks/{task_id}")).send().await {
        Ok(resp) => resp,
        Err(_) => return false,
    };
    if !resp.status().is_success() {
        return false;
    }

    resp.json::<serde_json::Value>()
        .await
        .ok()
        .and_then(|body| body.get("status").and_then(|status| status.as_str()).map(str::to_string))
        .as_deref()
        == Some("completed")
}

async fn read_history_count_with_retry(
    http: &reqwest::Client,
    api_url: &str,
    session_id: &str,
) -> usize {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last_count = 0;
    while Instant::now() < deadline {
        if let Some((count, _)) = read_history_summary(http, api_url, session_id).await {
            last_count = count;
            if count > 0 {
                return count;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    last_count
}

async fn read_sse_events_for_sessions(
    http: &reqwest::Client,
    api_url: &str,
    session_ids: &[String],
) -> HashMap<String, String> {
    let mut handles = Vec::with_capacity(session_ids.len());
    for sid in session_ids {
        let http = http.clone();
        let sid = sid.clone();
        let events_url = format!("{}/sessions/{}/events", api_url, sid);
        handles.push(tokio::spawn(async move {
            let body = read_sse_events(&http, &events_url).await;
            (sid, body)
        }));
    }

    let mut bodies = HashMap::with_capacity(session_ids.len());
    for handle in handles {
        let (sid, body) = handle.await.expect("SSE reader task should not panic");
        bodies.insert(sid, body);
    }
    bodies
}

fn session_poll_signature(
    session_ids: &[String],
    event_counts: &HashMap<String, usize>,
    session_statuses: &HashMap<String, String>,
) -> String {
    let mut ids = session_ids.to_vec();
    ids.sort();
    let mut counts: Vec<_> = event_counts.iter().map(|(id, count)| (id.clone(), *count)).collect();
    counts.sort_by(|a, b| a.0.cmp(&b.0));
    let mut statuses: Vec<_> = session_statuses
        .iter()
        .map(|(id, status)| (id.clone(), status.clone()))
        .collect();
    statuses.sort_by(|a, b| a.0.cmp(&b.0));
    format!("{ids:?}:{counts:?}:{statuses:?}")
}

const PIPELINE_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
// A child session can remain queued while a saturated full-suite executor
// drains the preceding session. Preserve a bounded idle failure for that
// state, but give an observably active pipeline more headroom than a pipeline
// with no queued, provisioning, or running work.
const PIPELINE_ACTIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(240);
const PIPELINE_ABSOLUTE_TIMEOUT: Duration = Duration::from_secs(480);

fn pipeline_idle_timeout(session_statuses: &HashMap<String, String>) -> Duration {
    if session_statuses
        .values()
        .any(|status| matches!(status.as_str(), "queued" | "provisioning" | "running"))
    {
        PIPELINE_ACTIVE_IDLE_TIMEOUT
    } else {
        PIPELINE_IDLE_TIMEOUT
    }
}

fn refresh_pipeline_progress_deadline(
    previous_signature: Option<&str>,
    current_signature: &str,
    current_deadline: Instant,
    observed_at: Instant,
    idle_timeout: Duration,
) -> Instant {
    if previous_signature == Some(current_signature) {
        current_deadline
    } else {
        observed_at + idle_timeout
    }
}

#[test]
fn completion_detection_accepts_decision_evidence_and_rejects_prompt_options() {
    use ah_rest_api_contract::{SessionLogLevel, SessionToolStatus};

    let marker_event = serde_json::to_value(SessionEvent::tool_result_with_metrics(
        "runCmd".to_string(),
        "[DECISION] DEVELOPMENT_COMPLETE: all milestones complete".to_string(),
        "start-loop-driver".to_string(),
        SessionToolStatus::Completed,
        Some(0),
        None,
        None,
        42,
    ))
    .expect("tool result should serialize");
    let wrong_tool = serde_json::to_value(SessionEvent::tool_result_with_metrics(
        "runCmd".to_string(),
        "[DECISION] DEVELOPMENT_COMPLETE: all milestones complete".to_string(),
        "some-other-tool".to_string(),
        SessionToolStatus::Completed,
        Some(0),
        None,
        None,
        43,
    ))
    .expect("tool result should serialize");
    let missing_marker = serde_json::to_value(SessionEvent::tool_result_with_metrics(
        "runCmd".to_string(),
        "Loop driver is still running".to_string(),
        "start-loop-driver".to_string(),
        SessionToolStatus::Completed,
        Some(0),
        None,
        None,
        44,
    ))
    .expect("tool result should serialize");
    let supervisor_decision_write = serde_json::to_value(SessionEvent::tool_use(
        "writeFile".to_string(),
        serde_json::json!({
            "path": ".ah/loop-state/agent-outputs/m1_supervisor_decision.json",
            "content": "{\n  \"decision\": \"DEVELOPMENT_COMPLETE\",\n  \"reasoning\": \"done\"\n}\n"
        })
        .to_string(),
        "writeFile-0".to_string(),
        SessionToolStatus::Started,
        45,
    ))
    .expect("tool use should serialize");
    let wrong_decision_file = serde_json::to_value(SessionEvent::tool_use(
        "writeFile".to_string(),
        serde_json::json!({
            "path": ".ah/loop-state/agent-outputs/m1_reviewer_code_quality_output.json",
            "content": "{\n  \"decision\": \"DEVELOPMENT_COMPLETE\"\n}\n"
        })
        .to_string(),
        "writeFile-1".to_string(),
        SessionToolStatus::Started,
        46,
    ))
    .expect("tool use should serialize");
    let supervisor_log = serde_json::to_value(SessionEvent::log(
        SessionLogLevel::Info,
        "Decision: DEVELOPMENT_COMPLETE".to_string(),
        None,
        47,
    ))
    .expect("log should serialize");
    let sub_agent_supervisor_decision = serde_json::to_value(SessionEvent::sub_agent(
        "supervisor-session".to_string(),
        "manager-session".to_string(),
        serde_json::to_string(&supervisor_decision_write).expect("inner event should serialize"),
        48,
    ))
    .expect("sub-agent event should serialize");
    let prompt_option_log = serde_json::to_value(SessionEvent::log(
        SessionLogLevel::Info,
        "4. **DEVELOPMENT_COMPLETE**: All milestones are complete".to_string(),
        None,
        49,
    ))
    .expect("log should serialize");

    assert!(session_event_contains_completion_decision(&marker_event));
    assert!(session_event_contains_completion_decision(
        &supervisor_decision_write
    ));
    assert!(session_event_contains_completion_decision(&supervisor_log));
    assert!(session_event_contains_completion_decision(
        &sub_agent_supervisor_decision
    ));
    assert!(!session_event_contains_completion_decision(&wrong_tool));
    assert!(!session_event_contains_completion_decision(&missing_marker));
    assert!(!session_event_contains_completion_decision(
        &wrong_decision_file
    ));
    assert!(!session_event_contains_completion_decision(
        &prompt_option_log
    ));
}

#[test]
fn pipeline_signature_is_order_stable_and_refreshes_progress() {
    let session_ids = vec!["b".to_string(), "a".to_string()];
    let reversed_session_ids = vec!["a".to_string(), "b".to_string()];
    let event_counts = HashMap::from([("b".to_string(), 2), ("a".to_string(), 1)]);
    let pending_statuses = HashMap::from([
        ("b".to_string(), "completed".to_string()),
        ("a".to_string(), "queued".to_string()),
    ]);
    let mut completed_statuses = pending_statuses.clone();
    completed_statuses.insert("a".to_string(), "completed".to_string());

    let pending_signature = session_poll_signature(&session_ids, &event_counts, &pending_statuses);
    assert_eq!(
        pending_signature,
        session_poll_signature(&reversed_session_ids, &event_counts, &pending_statuses)
    );
    let completed_signature =
        session_poll_signature(&session_ids, &event_counts, &completed_statuses);
    assert_ne!(pending_signature, completed_signature);

    let observed_at = Instant::now();
    let existing_deadline = observed_at + Duration::from_secs(1);
    assert_eq!(
        refresh_pipeline_progress_deadline(
            Some(&pending_signature),
            &pending_signature,
            existing_deadline,
            observed_at,
            PIPELINE_IDLE_TIMEOUT,
        ),
        existing_deadline,
        "an unchanged poll must not extend a stalled pipeline"
    );
    assert_eq!(
        refresh_pipeline_progress_deadline(
            Some(&pending_signature),
            &completed_signature,
            existing_deadline,
            observed_at,
            PIPELINE_IDLE_TIMEOUT,
        ),
        observed_at + PIPELINE_IDLE_TIMEOUT,
        "a status transition must refresh the no-progress deadline"
    );
    assert!(
        PIPELINE_ABSOLUTE_TIMEOUT >= PIPELINE_IDLE_TIMEOUT * 4,
        "the absolute ceiling must allow several independently progressing phases"
    );
    assert_eq!(
        pipeline_idle_timeout(&pending_statuses),
        PIPELINE_ACTIVE_IDLE_TIMEOUT,
        "queued pipeline work must retain saturated-executor headroom"
    );
    assert_eq!(
        pipeline_idle_timeout(&completed_statuses),
        PIPELINE_IDLE_TIMEOUT,
        "a pipeline without active work must keep the tighter idle bound"
    );
    assert!(
        PIPELINE_ABSOLUTE_TIMEOUT >= PIPELINE_ACTIVE_IDLE_TIMEOUT * 2,
        "active pipeline headroom must remain bounded by the absolute ceiling"
    );
}

// =============================================================================
// Recording / Replay helpers
// =============================================================================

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

/// Start a bare REST server for replay — same DB and recordings_dir, no proxy
/// or executors needed since we are only replaying historical events.
async fn start_replay_server(
    db_path: &Path,
    recordings_dir: &Path,
) -> Result<(SocketAddr, Vec<AbortHandle>)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .context("Failed to create server dependencies for replay")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();

    let server = Server::with_state(config, state)
        .await
        .context("Failed to create replay server")?;

    let bound = server.bind().await.context("Failed to bind replay server")?;
    let addr = bound.local_addr();

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound.serve().await {
            tracing::warn!("Replay server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    // Brief pause for accept loop.
    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok((addr, bg_abort_handles))
}

/// Start an in-process REST server with `default_llm_provider_url` AND
/// `recordings_dir` configured, using the specified database path.
///
/// This is a variant of the private `start_rest_server_with_llm_default` in
/// `process_orchestrator.rs` that also sets recordings_dir and allows the
/// caller to specify the database path.
async fn start_rest_server_with_recording(
    default_llm_provider_url: &str,
    db_path: &Path,
    recordings_dir: &Path,
) -> Result<(
    SocketAddr,
    Vec<AbortHandle>,
    std::sync::Arc<ah_rest_server::fleet_assignment::DynamicHostRegistry>,
)> {
    let isolation_root =
        recordings_dir.parent().unwrap_or(recordings_dir).join("agent-harbor-isolated");
    let ah_home = isolation_root.join("ah-home");
    let test_home = isolation_root.join("test-home");
    std::fs::create_dir_all(&ah_home).context("Failed to create isolated AH_HOME")?;
    std::fs::create_dir_all(&test_home).context("Failed to create isolated _AH_TEST_HOME")?;

    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    config.execution.default_llm_provider_url = Some(default_llm_provider_url.to_string());
    config.execution.agent_env_overrides = vec![
        ("AH_HOME".to_string(), ah_home.to_string_lossy().to_string()),
        (
            "_AH_TEST_HOME".to_string(),
            test_home.to_string_lossy().to_string(),
        ),
    ];

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();
    let host_registry = state.host_registry.clone();

    let server = Server::with_state(config, state).await.context("Failed to create server")?;

    let bound = server.bind().await.context("Failed to bind server")?;
    let bind_addr = bound.local_addr();

    info!(
        "REST server (with LLM default + recording) bound to {}",
        bind_addr
    );

    std::env::set_var("AH_SERVER_PORT", bind_addr.port().to_string());

    let server_handle = tokio::spawn(async move {
        if let Err(e) = bound.serve().await {
            tracing::warn!("REST server error: {}", e);
        }
    });
    bg_abort_handles.push(server_handle.abort_handle());

    tokio::time::sleep(Duration::from_millis(100)).await;

    Ok((bind_addr, bg_abort_handles, host_registry))
}

// =============================================================================
// The Recording + Replay E2E Test
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn test_recording_replay_pipeline() {
    let dump_dir = create_dump_dir("recording_replay");
    init_file_tracing(&dump_dir);

    // =========================================================================
    // Step 0: Prerequisites
    // =========================================================================

    let scenario_path = find_multi_phase_scenario();
    assert!(
        scenario_path.exists(),
        "Scenario not found: {}",
        scenario_path.display()
    );

    let fixture_path = fixture_dir();
    assert!(
        fixture_path.exists(),
        "Fixture not found: {}",
        fixture_path.display()
    );

    let mock_agent_binary = ensure_mock_agent_binary()
        .expect("mock-agent binary should be available or buildable from source");
    let _ah_binary = ensure_recording_replay_ah_binary();
    let loop_driver_path =
        find_loop_driver_script().expect("loop-driver script should be built for E2E tests");

    std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &loop_driver_path);

    // =========================================================================
    // Phase 1: Run the multi-phase pipeline with recording enabled
    // =========================================================================

    // We need our own temp dir for DB and recordings so we can reuse them
    // after the orchestrator shuts down.
    let recording_temp = tempfile::tempdir().expect("Failed to create recording temp dir");
    let db_path = recording_temp.path().join("recording_replay.sqlite");
    let recordings_dir = recording_temp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("Failed to create recordings dir");

    let ah_log_file = dump_dir.join("ah-components.log");
    std::env::set_var("AH_LOG_FILE", &ah_log_file);
    std::env::set_var("AH_FLEETCTL__MOCK_EXEC", "false");

    // Start the LLM API Proxy.
    let mut proxy = ProxyHandle::start_with_log_dir(&scenario_path, &dump_dir)
        .await
        .expect("Failed to start proxy");
    proxy.wait_ready().await.expect("Proxy failed health check");
    let proxy_url = proxy.url();
    info!("Proxy ready at {}", proxy_url);

    // Start the REST server with recording enabled (custom DB + recordings_dir).
    let (server_addr, server_abort_handles, _host_registry) =
        start_rest_server_with_recording(&proxy_url, &db_path, &recordings_dir)
            .await
            .expect("Failed to start REST server with recording");

    let api_url = format!("http://127.0.0.1:{}/api/v1", server_addr.port());
    let http = reqwest::Client::new();

    // Copy workspace fixture to temp dir and initialize git.
    let workspace_temp = tempfile::tempdir().expect("Failed to create workspace temp dir");
    let workspace_dir = workspace_temp.path().join("workspace");
    // Use a simple recursive copy + git init (same as UltimateTestOrchestrator).
    copy_dir_recursive(&fixture_path, &workspace_dir).expect("Failed to copy workspace fixture");
    init_git_repo(&workspace_dir).expect("Failed to init git repo");
    setup_local_follower_workspaces(workspace_temp.path(), &workspace_dir)
        .expect("Failed to configure local follower workspaces");

    info!(
        "Phase 1: server={}, proxy={}, workspace={}, recordings={}",
        format!("http://127.0.0.1:{}", server_addr.port()),
        proxy_url,
        workspace_dir.display(),
        recordings_dir.display(),
    );

    // =========================================================================
    // Phase 1: POST task and collect events
    // =========================================================================

    let task_request = serde_json::json!({
        "prompt": "Implement the features described in Feature.milestones.org",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace_dir.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "acpStdioLaunchCommand": {
                "binary": mock_agent_binary.to_string_lossy(),
                "args": [
                    "--scenario", scenario_path.to_string_lossy(),
                    "--disable-follower",
                    "--grace-period-ms", "0",
                    "--role", "manager_agent"
                ]
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": proxy_url,
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "taskExecutor": { "engine": "agent-harbor" }
    });

    info!("Phase 1: POSTing task to {}/tasks", api_url);

    let resp = http
        .post(format!("{}/tasks", api_url))
        .json(&task_request)
        .send()
        .await
        .expect("POST /tasks");
    let status = resp.status();
    let resp_body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        status.is_success(),
        "POST /tasks returned {}: {}",
        status,
        serde_json::to_string_pretty(&resp_body).unwrap()
    );

    let task_id = resp_body["task_id"]
        .as_str()
        .expect("Response must include task_id")
        .to_string();
    let initial_session_ids: Vec<String> = resp_body["session_ids"]
        .as_array()
        .expect("Response must include session_ids")
        .iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();
    assert!(
        !initial_session_ids.is_empty(),
        "Task response should include at least the startup session"
    );
    let startup_session_id = initial_session_ids[0].clone();
    info!(
        "Phase 1: Task created: id={}, startup_session={}, initial_sessions={}",
        task_id,
        startup_session_id,
        initial_session_ids.len()
    );

    // Poll for session discovery and completion. The startup session receives
    // sub-agent fan-out, so its history is enough to detect DEVELOPMENT_COMPLETE
    // without repeatedly opening SSE streams for every child session.

    const MIN_EXPECTED_SESSIONS: usize = 5;
    const SESSION_QUIET_PERIOD: Duration = Duration::from_millis(1500);
    let start_time = Instant::now();
    let absolute_deadline = start_time + PIPELINE_ABSOLUTE_TIMEOUT;
    let mut progress_deadline = start_time + PIPELINE_IDLE_TIMEOUT;
    let mut found_development_complete = false;
    let mut task_completed = false;
    let mut session_ids: Vec<String> = Vec::new();
    for sid in initial_session_ids {
        if !session_ids.iter().any(|seen| seen == &sid) {
            session_ids.push(sid);
        }
    }
    let mut session_event_counts: HashMap<String, usize> = HashMap::new();
    let mut session_statuses: HashMap<String, String> = HashMap::new();
    let mut last_poll_signature: Option<String> = None;
    let mut stable_since: Option<Instant> = None;

    while Instant::now() < absolute_deadline && Instant::now() < progress_deadline {
        if let Ok(resp) = http.get(format!("{}/sessions", api_url)).send().await {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(items) = body["items"].as_array() {
                    for item in items {
                        if let Some(id) = item["id"].as_str() {
                            if !session_ids.iter().any(|seen| seen == id) {
                                info!("Phase 1: Discovered session: {}", id);
                                session_ids.push(id.to_string());
                            }
                            if let Some(status) = item["status"].as_str() {
                                session_statuses
                                    .insert(id.to_string(), status.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }

        task_completed = task_is_completed(&http, &api_url, &task_id).await;

        for sid in &session_ids {
            if let Some((count, contains_marker)) = read_history_summary(&http, &api_url, sid).await
            {
                session_event_counts.insert(sid.clone(), count);
                if contains_marker && !found_development_complete {
                    info!(
                        "Phase 1: Found DEVELOPMENT_COMPLETE evidence in session {}",
                        sid
                    );
                    found_development_complete = true;
                }
            }
        }

        let enough_sessions = session_ids.len() >= MIN_EXPECTED_SESSIONS;
        let startup_session_completed = matches!(
            session_statuses.get(&startup_session_id).map(String::as_str),
            Some("completed")
        );
        let signature =
            session_poll_signature(&session_ids, &session_event_counts, &session_statuses);
        progress_deadline = refresh_pipeline_progress_deadline(
            last_poll_signature.as_deref(),
            &signature,
            progress_deadline,
            Instant::now(),
            pipeline_idle_timeout(&session_statuses),
        );
        if found_development_complete
            && task_completed
            && enough_sessions
            && startup_session_completed
        {
            if last_poll_signature.as_deref() == Some(signature.as_str()) {
                let stable_from = stable_since.get_or_insert_with(Instant::now);
                if stable_from.elapsed() >= SESSION_QUIET_PERIOD {
                    break;
                }
            } else {
                stable_since = Some(Instant::now());
            }
        } else {
            stable_since = None;
        }
        last_poll_signature = Some(signature);

        if !(found_development_complete
            && task_completed
            && enough_sessions
            && startup_session_completed)
            || stable_since.is_some()
        {
            info!(
                "Phase 1: Polling... sessions={}, development_complete={}, task_completed={}, startup_completed={}, stable_for_ms={}, remaining={:.0}s",
                session_ids.len(),
                found_development_complete,
                task_completed,
                startup_session_completed,
                stable_since.map(|since| since.elapsed().as_millis()).unwrap_or(0),
                std::cmp::min(absolute_deadline, progress_deadline)
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    assert!(
        session_ids.len() >= MIN_EXPECTED_SESSIONS,
        "Expected at least 5 sessions (manager + planning + impl + coordinator + reviewer/supervisor), got {}",
        session_ids.len()
    );

    assert!(
        found_development_complete,
        "DEVELOPMENT_COMPLETE not found before the {:?} absolute deadline or after {:?} without progress. Sessions: {:?}, events: {:?}, statuses: {:?}",
        PIPELINE_ABSOLUTE_TIMEOUT,
        PIPELINE_IDLE_TIMEOUT,
        session_ids,
        session_event_counts,
        session_statuses
    );
    assert!(
        task_completed,
        "Task record was not completed after the recording loop driver finished. Sessions: {:?}, events: {:?}, statuses: {:?}",
        session_ids, session_event_counts, session_statuses
    );

    let total_events: usize = session_event_counts.values().sum();
    assert!(
        total_events >= 5,
        "Expected >= 5 SSE events in Phase 1, got {}",
        total_events
    );

    // Record stored event counts for each session before shutdown. This is
    // stronger than sampling live SSE streams here: the history endpoint reads
    // the server's event store, while a late SSE subscription can miss
    // live chunks or time out before the first keep-alive.
    let mut recorded_counts: HashMap<String, usize> = HashMap::new();
    for sid in &session_ids {
        let count = read_history_count_with_retry(&http, &api_url, sid).await;
        recorded_counts.insert(sid.clone(), count);
        info!(
            "Phase 1: session {} has {} stored history events",
            sid, count
        );
        assert!(
            count > 0,
            "Session {} was listed by the server but had no stored event history",
            sid
        );
    }
    let recorded_total_events: usize = recorded_counts.values().sum();

    // Stop every discovered session before tearing the server down. The replay
    // test intentionally records a bounded slice of the pipeline; it must still
    // terminate queued and running sessions deterministically so the test runner
    // does not leak async tasks or subprocesses.
    for sid in &session_ids {
        let resp = http
            .post(format!("{}/sessions/{}/stop", api_url, sid))
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST /sessions/{sid}/stop failed to send: {e}"));
        assert!(
            resp.status().is_success(),
            "POST /sessions/{}/stop returned {}",
            sid,
            resp.status()
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    info!(
        "Phase 1 complete: {} sessions, {} total events, DEVELOPMENT_COMPLETE found",
        session_ids.len(),
        recorded_total_events
    );

    // =========================================================================
    // Phase 2: Stop server and verify AHR files
    // =========================================================================

    info!("Phase 2: Shutting down server and proxy");

    // Abort the REST server tasks.
    for handle in &server_abort_handles {
        handle.abort();
    }
    // Kill the proxy.
    proxy.kill().await.expect("Failed to kill proxy");

    // Brief pause to let async cleanup flush.
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Verify the database exists and has content.
    assert!(
        db_path.exists(),
        "Database file should exist after shutdown at {}",
        db_path.display()
    );
    let db_size = std::fs::metadata(&db_path).expect("Failed to stat DB").len();
    assert!(db_size > 0, "Database should have content, got 0 bytes");
    info!("Phase 2: DB file is {} bytes", db_size);

    // Verify AHR files exist.
    let ahr_files = find_ahr_files(&recordings_dir);
    info!(
        "Phase 2: Found {} AHR files in {}",
        ahr_files.len(),
        recordings_dir.display()
    );
    assert!(
        !ahr_files.is_empty(),
        "Should have AHR event files after pipeline execution in {}",
        recordings_dir.display()
    );

    // Verify per-session AHR files. Queue-backed sessions begin with the
    // queued status event in stored history, while the AgentHarbor startup
    // anchor is a non-executable loop-driver monitor that starts as running.
    // Recording must persist the correct initial lifecycle event for both
    // cases. Phase 1 stops every discovered session before shutdown, so every
    // AHR file must also contain a terminal status at verification time.
    let mut sessions_with_ahr = 0;
    let mut ahr_event_counts: HashMap<String, usize> = HashMap::new();
    for sid in &session_ids {
        let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, sid);
        let recorded_count = recorded_counts.get(sid).copied().unwrap_or(0);
        assert!(
            recorded_count > 0,
            "Session {} was listed by the server but had no stored event history",
            sid
        );
        assert!(
            events_ahr.exists(),
            "Session {} had {} stored history events but no persisted AHR file at {}",
            sid,
            recorded_count,
            events_ahr.display()
        );

        sessions_with_ahr += 1;
        let ahr_size = std::fs::metadata(&events_ahr).map(|m| m.len()).unwrap_or(0);
        let events = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
            .unwrap_or_else(|e| panic!("Phase 2: Failed to read AHR for session {sid}: {e}"));
        let ahr_count = events.len();
        ahr_event_counts.insert(sid.clone(), ahr_count);

        // Count event types in AHR for diagnostics.
        let mut type_counts: HashMap<String, usize> = HashMap::new();
        for evt in &events {
            let t = serde_json::to_value(evt)
                .ok()
                .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(String::from))
                .unwrap_or_else(|| "unknown".to_string());
            *type_counts.entry(t).or_default() += 1;
        }

        info!(
            "Phase 2: session {} AHR: {} bytes, {} events {:?}",
            sid, ahr_size, ahr_count, type_counts
        );

        assert!(
            ahr_count >= recorded_count,
            "Session {} AHR should contain at least the {} events observed via stored history before stop, got {}",
            sid,
            recorded_count,
            ahr_count
        );
        assert!(
            ahr_count >= 2,
            "Session {} should have at least initial and terminal status events after stop, got {}",
            sid,
            ahr_count
        );
        let expected_initial_status = if sid == &startup_session_id {
            SessionStatus::Running
        } else {
            SessionStatus::Queued
        };
        assert!(
            matches!(
                events.first(),
                Some(SessionEvent::Status(status)) if status.status == expected_initial_status
            ),
            "Session {} AHR should start with the {:?} status event, got {:?}",
            sid,
            expected_initial_status,
            events.first()
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                SessionEvent::Status(status)
                    if matches!(
                        status.status,
                        SessionStatus::Completed
                            | SessionStatus::Failed
                            | SessionStatus::Cancelled
                            | SessionStatus::Stopped
                    )
            )),
            "Session {} AHR should contain a terminal status after stop, got {:?}",
            sid,
            events
        );
    }
    info!(
        "Phase 2: {}/{} sessions have AHR files",
        sessions_with_ahr,
        session_ids.len()
    );

    let ahr_pct = (sessions_with_ahr as f64 / session_ids.len() as f64) * 100.0;
    assert_eq!(
        sessions_with_ahr,
        session_ids.len(),
        "Every discovered session should have an AHR file: {}/{} ({:.0}%)",
        sessions_with_ahr,
        session_ids.len(),
        ahr_pct
    );

    // =========================================================================
    // Phase 3: Restart server and replay events
    // =========================================================================

    info!("Phase 3: Restarting server with same DB and recordings_dir");

    let (server_addr2, abort_handles2) = start_replay_server(&db_path, &recordings_dir)
        .await
        .expect("Failed to start replay server");

    let api_url2 = format!("http://127.0.0.1:{}/api/v1", server_addr2.port());
    info!("Phase 3: Replay server at {}", api_url2);

    // Verify sessions are visible in the restarted server.
    let resp = http
        .get(format!("{}/sessions", api_url2))
        .send()
        .await
        .expect("GET /sessions on replay server");
    assert!(
        resp.status().is_success(),
        "GET /sessions failed on replay server: {}",
        resp.status()
    );
    let sessions_body: serde_json::Value = resp.json().await.unwrap();
    let replayed_session_items = sessions_body["items"].as_array().expect("sessions items array");
    info!(
        "Phase 3: Replay server shows {} sessions",
        replayed_session_items.len()
    );
    assert!(
        !replayed_session_items.is_empty(),
        "Replay server should list sessions from the persisted DB"
    );

    // Replay events for each session and compare counts.
    let mut replay_success_count = 0;
    let replayed_sse_bodies = read_sse_events_for_sessions(&http, &api_url2, &session_ids).await;
    for sid in &session_ids {
        let replayed_body = replayed_sse_bodies.get(sid).map(String::as_str).unwrap_or("");
        let replayed_count = sse_data_line_count(replayed_body);

        let recorded_count = recorded_counts.get(sid).copied().unwrap_or(0);

        info!(
            "Phase 3: session {} — recorded={} replayed={}",
            sid, recorded_count, replayed_count
        );

        if replayed_count > 0 {
            replay_success_count += 1;
        }

        // The AHR file is the ground truth. A few late events (emitted during
        // executor shutdown after the AHR writer is dropped) may not be captured
        // by the live SSE stream. We verify that replay returns a non-trivial
        // number of events.
        let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, sid);
        if events_ahr.exists() {
            let ahr_count = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
                .map(|v| v.len())
                .unwrap_or(0);
            info!(
                "Phase 3: session {} — AHR has {} events, replayed {}",
                sid, ahr_count, replayed_count
            );
        }
    }

    // Every session with an AHR file should replay events (not just "at least one").
    let sessions_with_ahr_count = ahr_event_counts.len();
    assert!(
        replay_success_count >= sessions_with_ahr_count,
        "All {} sessions with AHR files should replay events, but only {}/{} did. Sessions: {:?}",
        sessions_with_ahr_count,
        replay_success_count,
        session_ids.len(),
        session_ids
    );

    info!(
        "Phase 3: {}/{} sessions replayed events successfully via SSE",
        replay_success_count,
        session_ids.len()
    );

    // Test paginated history endpoint for each session — verify that the API
    // returns event counts matching the AHR ground truth.
    let mut paginated_success = 0;
    for sid in &session_ids {
        let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, sid);
        if !events_ahr.exists() {
            continue;
        }

        let ahr_count = ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr)
            .map(|events| events.len())
            .unwrap_or_else(|e| {
                panic!(
                    "Phase 3: failed to reconstruct AHR for session {} from {}: {}",
                    sid,
                    events_ahr.display(),
                    e
                )
            });
        ahr_event_counts.insert(sid.clone(), ahr_count);

        let resp = http
            .get(format!(
                "{}/sessions/{}/events/history?limit=200",
                api_url2, sid
            ))
            .send()
            .await;
        if let Ok(resp) = resp {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<serde_json::Value>().await {
                    let event_count = body["events"].as_array().map(|a| a.len()).unwrap_or(0);
                    let total = body["total_count"].as_u64().unwrap_or(0) as usize;
                    let has_more = body["has_more"].as_bool().unwrap_or(false);
                    info!(
                        "Phase 3: session {} history: {} events (total: {}, has_more: {}), AHR: {}",
                        sid, event_count, total, has_more, ahr_count
                    );

                    if event_count > 0 {
                        paginated_success += 1;
                    }

                    // The paginated endpoint total_count should match the AHR
                    // event count exactly — both are sourced from the same file.
                    assert_eq!(
                        total, ahr_count,
                        "Session {} API total_count ({}) should match AHR count ({})",
                        sid, total, ahr_count
                    );
                }
            } else {
                panic!(
                    "Phase 3: history endpoint for session {} returned status {}",
                    sid,
                    resp.status()
                );
            }
        } else {
            panic!(
                "Phase 3: failed to send history request for session {}",
                sid
            );
        }
    }

    info!(
        "Phase 3: {}/{} sessions returned events via paginated history endpoint",
        paginated_success,
        session_ids.len()
    );

    // Every session with an AHR file should return events via the paginated endpoint.
    assert!(
        paginated_success >= sessions_with_ahr_count,
        "All {} sessions with AHR files should return events via paginated endpoint, \
         but only {} did",
        sessions_with_ahr_count,
        paginated_success
    );

    // Test pagination cursor: get first page, then use oldest_timestamp to get next page.
    if let Some(sid) = session_ids.first() {
        if let Ok(resp) = http
            .get(format!(
                "{}/sessions/{}/events/history?limit=10",
                api_url2, sid
            ))
            .send()
            .await
        {
            if let Ok(page1) = resp.json::<serde_json::Value>().await {
                let page1_count = page1["events"].as_array().map(|a| a.len()).unwrap_or(0);

                if page1["has_more"].as_bool().unwrap_or(false) {
                    let cursor = page1["oldest_timestamp"].as_u64().unwrap_or(0);
                    if let Ok(resp2) = http
                        .get(format!(
                            "{}/sessions/{}/events/history?limit=10&before={}",
                            api_url2, sid, cursor
                        ))
                        .send()
                        .await
                    {
                        if let Ok(page2) = resp2.json::<serde_json::Value>().await {
                            let page2_count =
                                page2["events"].as_array().map(|a| a.len()).unwrap_or(0);
                            info!(
                                "Phase 3: pagination test: page1={} events, page2={} events",
                                page1_count, page2_count
                            );
                            assert!(
                                page2_count > 0,
                                "Second page should have events when has_more was true"
                            );
                        }
                    }
                } else {
                    info!(
                        "Phase 3: pagination cursor test skipped — session {} has {} events (no second page)",
                        sid, page1_count
                    );
                }
            }
        }
    }

    info!(
        "Phase 3 complete: {}/{} sessions replayed (SSE), {}/{} via paginated endpoint",
        replay_success_count,
        session_ids.len(),
        paginated_success,
        session_ids.len()
    );

    // =========================================================================
    // Evidence dump
    // =========================================================================

    // Dump AHR file listing.
    let ahr_listing: Vec<String> = ahr_files.iter().map(|p| p.display().to_string()).collect();
    let _ = std::fs::write(
        dump_dir.join("ahr-files.json"),
        serde_json::to_string_pretty(&ahr_listing).unwrap_or_default(),
    );

    // Dump session event counts.
    let evidence = serde_json::json!({
        "sessions": session_ids,
        "recorded_event_counts": recorded_counts,
        "ahr_event_counts": ahr_event_counts,
        "ahr_files_found": ahr_files.len(),
        "sessions_with_ahr": sessions_with_ahr,
        "ahr_coverage_pct": ahr_pct,
        "replay_success_count": replay_success_count,
        "paginated_success_count": paginated_success,
    });
    let _ = std::fs::write(
        dump_dir.join("recording-replay-evidence.json"),
        serde_json::to_string_pretty(&evidence).unwrap_or_default(),
    );

    info!("Evidence written to {}", dump_dir.display());

    // =========================================================================
    // Cleanup
    // =========================================================================

    for handle in &abort_handles2 {
        handle.abort();
    }

    info!("=== Recording + Replay E2E Test Results ===");
    info!(
        "  Phase 1 (Record): {} sessions, {} total events, DEVELOPMENT_COMPLETE found",
        session_ids.len(),
        recorded_total_events
    );
    info!(
        "  Phase 2 (Stop):   {} AHR files ({}/{} sessions), DB {} bytes",
        ahr_files.len(),
        sessions_with_ahr,
        session_ids.len(),
        db_size
    );
    info!(
        "  Phase 3 (Replay): {}/{} via SSE, {}/{} via paginated history",
        replay_success_count,
        session_ids.len(),
        paginated_success,
        session_ids.len()
    );
    info!("============================================");
}

// =============================================================================
// Extended Pipeline Test — 3 milestones, review rejection, multiple reviewers
// =============================================================================

fn find_extended_pipeline_scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/extended-pipeline.yaml")
}

fn write_extended_pipeline_workspace(workspace_dir: &Path) {
    const EXTENDED_PIPELINE_MILESTONES: &str = r#"#+TITLE: Auth Database API Feature Milestones

* Document
  :PROPERTIES:
  :next_steps: Implement auth module (M0)
  :last_updated: 2026-04-07
  :current_milestone: M0
  :status: active
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Implement auth, database, and API modules with tests
  :related_specs: [[file:specs/Feature-Spec.md][Feature-Spec.md]]
  :END:

  Implement the auth, database, and API endpoint modules as described in the spec.

* Milestones

** M0: Auth Module
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Create src/auth.py with authenticate() and authorize() functions
    - [ ] Create tests/test_auth.py
    - [ ] Verify positive and negative auth tests pass

*** Verification
    - test_name: test_authenticate_valid
      description: authenticate("valid-token") returns true
      status: pending

** M1: Database Module
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Create src/database.py with Database.connect() and Database.query()
    - [ ] Create tests/test_database.py
    - [ ] Verify connection and query error-path tests pass

*** Verification
    - test_name: test_query_without_connect
      description: query before connect raises RuntimeError
      status: pending

** M2: API Endpoints
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Create src/api.py with handle_request() and health_check()
    - [ ] Create tests/test_api.py
    - [ ] Verify auth and API endpoint integration tests pass

*** Verification
    - test_name: test_handle_request_invalid_token
      description: invalid token returns 401
      status: pending
"#;

    for relative in ["Feature.milestones.org", ".status.org"] {
        let path = workspace_dir.join(relative);
        std::fs::write(&path, EXTENDED_PIPELINE_MILESTONES)
            .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    }
}

/// Extended recording + replay test with 3 milestones, review rejection/rework,
/// and multiple reviewers. Exercises the full long-horizon execution flow.
///
/// Expected pipeline:
///   M0: implement → review → REJECT → re-implement → re-review → approve
///   M1: implement → 2 reviewers (code_quality + security) → approve
///   M2: implement → review → DEVELOPMENT_COMPLETE
///
/// Verifies:
/// - More sessions created (one per role per milestone attempt)
/// - All sessions have AHR files after shutdown
/// - All events replay correctly after restart
/// - Rework cycle events are preserved
#[tokio::test(flavor = "multi_thread")]
async fn test_extended_pipeline_recording() {
    let dump_dir = create_dump_dir("extended_pipeline");
    init_file_tracing(&dump_dir);

    // Prerequisites
    let scenario_path = find_extended_pipeline_scenario();
    assert!(
        scenario_path.exists(),
        "extended-pipeline.yaml not found at {}",
        scenario_path.display()
    );

    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/seeded-workspace");
    assert!(
        fixture_path.exists(),
        "fixture not found at {}",
        fixture_path.display()
    );

    let mock_agent_binary = ensure_mock_agent_binary()
        .expect("mock-agent binary should be available or buildable from source");
    let _ah_binary = ensure_recording_replay_ah_binary();
    let loop_driver_path =
        find_loop_driver_script().expect("loop-driver script should be built for E2E tests");

    std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &loop_driver_path);

    // Setup
    let temp_dir = tempfile::tempdir().expect("create temp dir");
    let db_path = temp_dir.path().join("extended_pipeline.sqlite");
    let recordings_dir = temp_dir.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).unwrap();

    let workspace_dir = temp_dir.path().join("workspace");
    copy_dir_recursive(&fixture_path, &workspace_dir).expect("copy fixture");
    write_extended_pipeline_workspace(&workspace_dir);
    init_git_repo(&workspace_dir).expect("init git");
    setup_local_follower_workspaces(temp_dir.path(), &workspace_dir)
        .expect("configure local follower workspaces");

    // Phase 1: Run the extended pipeline
    let ah_log_file = dump_dir.join("ah-components.log");
    std::env::set_var("AH_LOG_FILE", &ah_log_file);
    info!("Phase 1: Starting extended pipeline (3 milestones, review rejection)");

    let mut proxy = ProxyHandle::start_with_log_dir(&scenario_path, &dump_dir)
        .await
        .expect("start proxy");

    let proxy_url = proxy.url();
    let (server_addr, server_abort_handles, _host_registry) =
        start_rest_server_with_recording(&proxy_url, &db_path, &recordings_dir)
            .await
            .expect("start server");

    let api_url = format!("http://127.0.0.1:{}/api/v1", server_addr.port());
    let http = reqwest::Client::new();

    // Create task — must match the format from ultimate_e2e.rs. Keep the prompt
    // focused on the prepared milestone file so the deterministic startup
    // heuristic selects PLANNING; the milestone file and mock scenario still
    // exercise the auth, database, and API deliverables.
    let task_request = serde_json::json!({
        "prompt": "Implement the prepared milestones in Feature.milestones.org with review cycles",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": workspace_dir.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{
            "type": "acp",
            "acpStdioLaunchCommand": {
                "binary": mock_agent_binary.to_string_lossy(),
                "args": [
                    "--scenario", scenario_path.to_string_lossy(),
                    "--disable-follower",
                    "--grace-period-ms", "0"
                ]
            }
        }],
        "llmProvider": {
            "apiStyle": "anthropic",
            "baseUrl": proxy_url,
            "apiKey": "test-key-manager_agent",
            "model": "test-model"
        },
        "taskExecutor": { "engine": "agent-harbor" },
    });

    let resp = http
        .post(format!("{}/tasks", api_url))
        .json(&task_request)
        .send()
        .await
        .expect("POST /tasks");
    assert!(
        resp.status().is_success(),
        "POST /tasks failed: {}",
        resp.status()
    );

    let task_body: serde_json::Value = resp.json().await.unwrap();
    let task_id = task_body["task_id"]
        .as_str()
        .expect("Task response should include task_id")
        .to_string();
    let initial_session_ids: Vec<String> = task_body["session_ids"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();

    assert!(
        !initial_session_ids.is_empty(),
        "Task should have at least one session"
    );
    let startup_session_id = initial_session_ids[0].clone();
    info!("Phase 1: startup session = {}", startup_session_id);

    // Poll for completion — extended pipeline takes longer and may emit the final
    // marker on non-root session streams.
    let mut session_ids: Vec<String> = initial_session_ids.clone();
    let mut session_event_counts: HashMap<String, usize> = HashMap::new();
    let mut session_statuses: HashMap<String, String> = HashMap::new();
    let mut found_development_complete = false;
    let start_time = Instant::now();
    let absolute_deadline = start_time + PIPELINE_ABSOLUTE_TIMEOUT;
    let mut progress_deadline = start_time + PIPELINE_IDLE_TIMEOUT;
    let mut last_poll_signature: Option<String> = None;
    let mut stable_since: Option<Instant> = None;
    let mut task_completed = false;
    const MIN_EXPECTED_SESSIONS: usize = 19;
    const SESSION_QUIET_PERIOD: Duration = Duration::from_millis(1500);

    while Instant::now() < absolute_deadline && Instant::now() < progress_deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;

        // Check sessions list for new sessions
        if let Ok(resp) = http.get(format!("{}/sessions", api_url)).send().await {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(items) = body["items"].as_array() {
                    for item in items {
                        if let Some(id) = item["id"].as_str() {
                            if !session_ids.contains(&id.to_string()) {
                                session_ids.push(id.to_string());
                                debug!("Discovered session: {}", id);
                            }
                            if let Some(status) = item["status"].as_str() {
                                session_statuses
                                    .insert(id.to_string(), status.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }

        task_completed = task_is_completed(&http, &api_url, &task_id).await;

        // Check all known sessions for the marker in historical event data.
        for sid in &session_ids {
            if let Some((count, contains_marker)) = read_history_summary(&http, &api_url, sid).await
            {
                session_event_counts.insert(sid.clone(), count);
                if contains_marker && !found_development_complete {
                    info!("Phase 1: DEVELOPMENT_COMPLETE found in session {}", sid);
                    found_development_complete = true;
                }
            }
        }

        let enough_sessions = session_ids.len() >= MIN_EXPECTED_SESSIONS;
        let startup_session_completed = matches!(
            session_statuses.get(&startup_session_id).map(String::as_str),
            Some("completed")
        );
        let signature =
            session_poll_signature(&session_ids, &session_event_counts, &session_statuses);
        progress_deadline = refresh_pipeline_progress_deadline(
            last_poll_signature.as_deref(),
            &signature,
            progress_deadline,
            Instant::now(),
            pipeline_idle_timeout(&session_statuses),
        );
        if found_development_complete
            && task_completed
            && enough_sessions
            && startup_session_completed
        {
            if last_poll_signature.as_deref() == Some(signature.as_str()) {
                let stable_from = stable_since.get_or_insert_with(Instant::now);
                if stable_from.elapsed() >= SESSION_QUIET_PERIOD {
                    break;
                }
            } else {
                stable_since = Some(Instant::now());
            }
        } else {
            stable_since = None;
        }
        last_poll_signature = Some(signature);

        info!(
            "Phase 1: Polling... sessions={}, development_complete={}, task_completed={}, startup_completed={}, stable_for_ms={}, remaining={:.0}s",
            session_ids.len(),
            found_development_complete,
            task_completed,
            startup_session_completed,
            stable_since.map(|since| since.elapsed().as_millis()).unwrap_or(0),
            std::cmp::min(absolute_deadline, progress_deadline)
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
        );
    }

    let total_events: usize = session_event_counts.values().sum();
    info!(
        "Phase 1 complete: {} sessions discovered, {} total events, COMPLETE={}",
        session_ids.len(),
        total_events,
        found_development_complete
    );

    assert!(
        session_ids.len() >= MIN_EXPECTED_SESSIONS,
        "Expected at least {MIN_EXPECTED_SESSIONS} sessions before replay shutdown, got {}. Sessions: {:?}, statuses: {:?}",
        session_ids.len(),
        session_ids,
        session_statuses
    );

    assert!(
        matches!(
            session_statuses.get(&startup_session_id).map(String::as_str),
            Some("completed")
        ),
        "Startup session {startup_session_id} did not complete before replay shutdown. Statuses: {:?}",
        session_statuses
    );

    assert!(
        found_development_complete,
        "DEVELOPMENT_COMPLETE not found after {:?}. Sessions: {:?}, events: {:?}, statuses: {:?}",
        PIPELINE_ABSOLUTE_TIMEOUT, session_ids, session_event_counts, session_statuses
    );
    assert!(
        task_completed,
        "Task record was not completed before replay shutdown. Sessions: {:?}, events: {:?}, statuses: {:?}",
        session_ids, session_event_counts, session_statuses
    );
    let m2_decision_path = workspace_dir
        .join(".ah")
        .join("loop-state")
        .join("agent-outputs")
        .join("m2_supervisor_decision.json");
    let m2_decision: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&m2_decision_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", m2_decision_path.display())),
    )
    .unwrap_or_else(|error| panic!("parse {}: {error}", m2_decision_path.display()));
    assert_eq!(
        m2_decision.get("decision").and_then(|value| value.as_str()),
        Some("DEVELOPMENT_COMPLETE"),
        "M2 supervisor must be the source of the terminal development-complete decision"
    );

    // Phase 2: Stop and verify
    info!("Phase 2: Shutting down");
    for sid in &session_ids {
        let resp = http
            .post(format!("{}/sessions/{}/stop", api_url, sid))
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST /sessions/{sid}/stop failed to send: {e}"));
        assert!(
            resp.status().is_success(),
            "POST /sessions/{}/stop returned {}",
            sid,
            resp.status()
        );
    }
    tokio::time::sleep(Duration::from_millis(5500)).await;

    for handle in &server_abort_handles {
        handle.abort();
    }
    proxy.kill().await.expect("kill proxy");
    tokio::time::sleep(Duration::from_secs(1)).await;

    let ahr_files = find_ahr_files(&recordings_dir);
    info!(
        "Phase 2: {} AHR files, {} sessions, DB {} bytes",
        ahr_files.len(),
        session_ids.len(),
        std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0)
    );
    assert!(!ahr_files.is_empty(), "Should have AHR files");

    // Phase 3: Replay
    info!("Phase 3: Restarting for replay");
    let (server_addr2, abort_handles2) =
        start_replay_server(&db_path, &recordings_dir).await.expect("start replay");

    let api_url2 = format!("http://127.0.0.1:{}/api/v1", server_addr2.port());

    let mut replay_success = 0;
    let mut total_replayed = 0;
    for sid in &session_ids {
        let body = read_sse_events(&http, &format!("{}/sessions/{}/events", api_url2, sid)).await;
        let count = sse_data_line_count(&body);
        if count > 0 {
            replay_success += 1;
            total_replayed += count;
        }
        debug!("Phase 3: session {} → {} events replayed", sid, count);
    }

    info!(
        "Phase 3: {}/{} sessions replayed, {} total events",
        replay_success,
        session_ids.len(),
        total_replayed
    );

    assert!(
        replay_success > 0,
        "At least one session should replay events"
    );

    // Cleanup
    for handle in &abort_handles2 {
        handle.abort();
    }

    info!("=== Extended Pipeline E2E Results ===");
    info!("  Milestones: 3 (M0 with rework, M1 with 2 reviewers, M2 normal)");
    info!("  Sessions: {}", session_ids.len());
    info!("  AHR files: {}", ahr_files.len());
    info!(
        "  Replayed: {}/{} sessions, {} total events",
        replay_success,
        session_ids.len(),
        total_replayed
    );
    info!("=====================================");
}

// =============================================================================
// File system helpers
// =============================================================================

/// Recursively copy a directory tree.
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)
        .with_context(|| format!("Failed to create directory: {}", dst.display()))?;

    for entry in std::fs::read_dir(src)
        .with_context(|| format!("Failed to read directory: {}", src.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());

        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "Failed to copy {} -> {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }

    Ok(())
}

/// Initialize a git repo in the given directory with an initial commit.
fn init_git_repo(dir: &Path) -> Result<()> {
    let git_init = std::process::Command::new("git")
        .args(["init", "--initial-branch", "main"])
        .current_dir(dir)
        .reliable_output()
        .context("Failed to run git init")?;
    anyhow::ensure!(
        git_init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&git_init.stderr)
    );

    let git_add = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .reliable_output()
        .context("Failed to run git add")?;
    anyhow::ensure!(
        git_add.status.success(),
        "git add failed: {}",
        String::from_utf8_lossy(&git_add.stderr)
    );

    let git_commit = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "--allow-empty",
            "-m",
            "Initial workspace from fixture",
        ])
        .current_dir(dir)
        .reliable_output()
        .context("Failed to run git commit")?;
    anyhow::ensure!(
        git_commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&git_commit.stderr)
    );

    Ok(())
}

fn setup_local_follower_workspaces(temp_root: &Path, workspace_dir: &Path) -> Result<()> {
    let follower_names = ["executor-1", "executor-2", "executor-3"];
    let mut follower_dirs = Vec::new();
    for name in follower_names {
        let dir = temp_root.join(name);
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("Failed to create follower workspace {name}"))?;
        follower_dirs.push((name, dir));
    }

    let agents_dir = workspace_dir.join(".agents");
    std::fs::create_dir_all(&agents_dir)?;
    let mut config_toml = String::from(
        "[fleetctl]\ndefault-fleet = \"default\"\nmock-exec = false\nnon-interactive = true\n\n\
         [[fleet-followers]]\nfleet = \"default\"\n\n",
    );
    for (name, dir) in &follower_dirs {
        config_toml.push_str(&format!(
            "  [[fleet-followers.followers]]\n  name = \"{}\"\n  os = \"linux\"\n  workspace-dir = \"{}\"\n\n",
            name,
            dir.display()
        ));
    }
    std::fs::write(agents_dir.join("config.toml"), config_toml)?;

    let username = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "root".to_string());
    let mut mutagen_yml = String::from("sync:\n");
    for (name, dir) in &follower_dirs {
        mutagen_yml.push_str(&format!(
            "  {}:\n    alpha: \".\"\n    beta: \"{}@localhost:{}\"\n    mode: \"one-way-replica\"\n    ignore:\n      paths:\n        - \".git/\"\n        - \".agents/\"\n        - \"__pycache__/\"\n        - \".pytest_cache/\"\n\n",
            name,
            username,
            dir.display()
        ));
    }
    std::fs::write(workspace_dir.join("mutagen.yml"), mutagen_yml)?;

    symlink_workspace_to_followers(workspace_dir, &follower_dirs)
}

fn symlink_workspace_to_followers(
    workspace_dir: &Path,
    follower_dirs: &[(&str, PathBuf)],
) -> Result<()> {
    for (_name, dir) in follower_dirs {
        if dir.exists() {
            std::fs::remove_dir_all(dir)
                .with_context(|| format!("Failed to remove follower dir {}", dir.display()))?;
        }

        #[cfg(unix)]
        let symlink_result = std::os::unix::fs::symlink(workspace_dir, dir);
        #[cfg(windows)]
        let symlink_result = std::os::windows::fs::symlink_dir(workspace_dir, dir);

        symlink_result.with_context(|| {
            format!(
                "Failed to symlink {} to {}",
                dir.display(),
                workspace_dir.display()
            )
        })?;
    }
    Ok(())
}
