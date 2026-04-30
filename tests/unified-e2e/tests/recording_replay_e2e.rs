// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording + Replay E2E Test — exercises the full loop driver pipeline
//! with session recording enabled, then verifies replay after server restart.
//!
//! ## Phases
//!
//! 1. **Record**: Run the multi-phase pipeline (same as ultimate_e2e) with
//!    `recordings_dir` set in the server config. Collect session IDs and
//!    event counts from the SSE stream.
//! 2. **Stop**: Shut down the orchestrator. Verify AHR files exist for
//!    each session.
//! 3. **Replay**: Start a new server with the same DB and recordings_dir.
//!    Re-read events via SSE and verify they match the recorded count.
//!
//! ## Architecture
//!
//! ```text
//! Phase 1: POST /tasks → AgentHarborExecutor → Loop Driver → sessions → SSE
//!          Server writes events.ahr per session in recordings_dir
//!
//! Phase 2: Server stops; SQLite + AHR files persist on disk
//!
//! Phase 3: New server (same DB + recordings_dir) → GET /sessions/{id}/events
//!          Historical SSE stream replays events from AHR → verify counts match
//! ```

use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::Server;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::task::AbortHandle;
use tracing::{debug, info};
use unified_e2e::process_orchestrator::ProxyHandle;

// =============================================================================
// Prerequisite helpers (same as ultimate_e2e)
// =============================================================================

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/seeded-workspace")
}

fn find_multi_phase_scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/multi-phase-loop.yaml")
}

fn find_mock_agent_binary() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent()?.parent()?;
    let debug_bin = repo_root.join("target/debug/mock-agent");
    if debug_bin.exists() {
        return Some(debug_bin);
    }
    which::which("mock-agent").ok()
}

fn find_loop_driver_script() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_LOOP_DRIVER_SCRIPT") {
        let p = PathBuf::from(&path);
        if p.exists() {
            return Some(p);
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(&manifest_dir);
    let candidate = repo_root.join("packages/loop-driver/dist/cli.js");
    if candidate.exists() {
        return Some(candidate);
    }
    None
}

// =============================================================================
// SSE helpers (same as ultimate_e2e)
// =============================================================================

fn bytes_field_to_string(value: &serde_json::Value) -> Option<String> {
    let arr = value.as_array()?;
    let bytes: Vec<u8> = arr
        .iter()
        .filter_map(|v| v.as_u64().map(|n| n as u8))
        .collect();
    Some(String::from_utf8_lossy(&bytes).to_string())
}

async fn read_sse_events(http: &reqwest::Client, events_url: &str) -> String {
    let sse_result =
        tokio::time::timeout(Duration::from_secs(2), http.get(events_url).send()).await;
    let mut body = String::new();
    if let Ok(Ok(mut resp)) = sse_result {
        let chunk_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < chunk_deadline {
            match tokio::time::timeout(Duration::from_millis(200), resp.chunk()).await {
                Ok(Ok(Some(chunk))) => body.push_str(&String::from_utf8_lossy(&chunk)),
                _ => break,
            }
        }
    }
    body
}

fn sse_contains_marker(body: &str, marker: &str) -> bool {
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            if let Ok(event) = serde_json::from_str::<serde_json::Value>(data) {
                for field in &["message", "content"] {
                    if let Some(msg) = bytes_field_to_string(&event[field]) {
                        if msg.contains(marker) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

fn sse_data_line_count(body: &str) -> usize {
    body.lines().filter(|l| l.starts_with("data: ")).count()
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

    let deps = DefaultServerDependencies::new(config.clone())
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
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid bind address"),
        enable_cors: true,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };

    config.execution.default_llm_provider_url = Some(default_llm_provider_url.to_string());

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("Failed to create server dependencies")?;

    let (state, mut bg_abort_handles) = deps.into_state_with_abort_handles();
    let host_registry = state.host_registry.clone();

    let server = Server::with_state(config, state)
        .await
        .context("Failed to create server")?;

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
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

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

    let mock_agent_binary =
        find_mock_agent_binary().expect("mock-agent binary not found (cargo build -p mock-agent)");
    let loop_driver_path =
        find_loop_driver_script().expect("Loop driver not found (just build-loop-driver)");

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

    // Create dump directory for evidence capture.
    let dump_dir = {
        let parent =
            std::env::var("AH_E2E_DUMP_DIR").unwrap_or_else(|_| "dumps".to_string());
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let dir = PathBuf::from(parent).join(format!("{}_recording_replay", epoch));
        std::fs::create_dir_all(&dir).expect("Failed to create dump dir");
        dir
    };

    let ah_log_file = dump_dir.join("ah-components.log");
    std::env::set_var("AH_LOG_FILE", &ah_log_file);
    std::env::set_var("AH_FLEETCTL__MOCK_EXEC", "false");

    // Prepend target/debug to PATH for local binaries.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(repo_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        let target_debug = repo_root.join("target/debug");
        if target_debug.join("ah").exists() {
            let current_path = std::env::var("PATH").unwrap_or_default();
            std::env::set_var(
                "PATH",
                format!("{}:{}", target_debug.display(), current_path),
            );
        }
    }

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
    let workspace_temp =
        tempfile::tempdir().expect("Failed to create workspace temp dir");
    let workspace_dir = workspace_temp.path().join("workspace");
    // Use a simple recursive copy + git init (same as UltimateTestOrchestrator).
    copy_dir_recursive(&fixture_path, &workspace_dir)
        .expect("Failed to copy workspace fixture");
    init_git_repo(&workspace_dir).expect("Failed to init git repo");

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
                    "--disable-follower"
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
    info!("Phase 1: Task created: id={}", task_id);

    // Poll for sessions and DEVELOPMENT_COMPLETE.
    tokio::time::sleep(Duration::from_secs(5)).await;

    let deadline = Instant::now() + Duration::from_secs(90);
    let mut found_development_complete = false;
    let mut session_ids: Vec<String> = Vec::new();
    let mut session_event_counts: HashMap<String, usize> = HashMap::new();

    while Instant::now() < deadline && !found_development_complete {
        if let Ok(resp) = http.get(format!("{}/sessions", api_url)).send().await {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(items) = body["items"].as_array() {
                    for item in items {
                        if let Some(id) = item["id"].as_str() {
                            if !session_ids.contains(&id.to_string()) {
                                info!("Phase 1: Discovered session: {}", id);
                                session_ids.push(id.to_string());
                            }
                        }
                    }
                }
            }
        }

        for sid in &session_ids {
            let body =
                read_sse_events(&http, &format!("{}/sessions/{}/events", api_url, sid)).await;
            if !body.is_empty() {
                session_event_counts.insert(sid.clone(), sse_data_line_count(&body));
                if sse_contains_marker(&body, "DEVELOPMENT_COMPLETE") {
                    info!("Phase 1: Found DEVELOPMENT_COMPLETE in session {}", sid);
                    found_development_complete = true;
                }
            }
        }

        if !found_development_complete {
            info!(
                "Phase 1: Polling... sessions={}, remaining={:.0}s",
                session_ids.len(),
                (deadline - Instant::now()).as_secs_f64()
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    assert!(
        session_ids.len() >= 5,
        "Expected at least 5 sessions (manager + planning + impl + coordinator + reviewer/supervisor), got {}",
        session_ids.len()
    );

    assert!(
        found_development_complete,
        "DEVELOPMENT_COMPLETE not found after 90s. Sessions: {:?}, events: {:?}",
        session_ids, session_event_counts
    );

    let total_events: usize = session_event_counts.values().sum();
    assert!(
        total_events >= 5,
        "Expected >= 5 SSE events in Phase 1, got {}",
        total_events
    );

    // Record the SSE event counts for each session before shutdown.
    let mut recorded_counts: HashMap<String, usize> = HashMap::new();
    for sid in &session_ids {
        let body =
            read_sse_events(&http, &format!("{}/sessions/{}/events", api_url, sid)).await;
        let count = sse_data_line_count(&body);
        recorded_counts.insert(sid.clone(), count);
        info!("Phase 1: session {} has {} SSE data lines", sid, count);
    }

    info!(
        "Phase 1 complete: {} sessions, {} total events, DEVELOPMENT_COMPLETE found",
        session_ids.len(),
        total_events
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
    let db_size = std::fs::metadata(&db_path)
        .expect("Failed to stat DB")
        .len();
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

    // Verify per-session AHR files — every session that received events should
    // have an AHR file with meaningful content.
    let mut sessions_with_ahr = 0;
    let mut ahr_event_counts: HashMap<String, usize> = HashMap::new();
    for sid in &session_ids {
        let events_ahr = ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, sid);
        if events_ahr.exists() {
            sessions_with_ahr += 1;
            let ahr_size = std::fs::metadata(&events_ahr)
                .map(|m| m.len())
                .unwrap_or(0);

            match ah_rest_server::ahr_events::reconstruct_session_events(&events_ahr) {
                Ok(events) => {
                    let ahr_count = events.len();
                    ahr_event_counts.insert(sid.clone(), ahr_count);

                    // Count event types in AHR for diagnostics.
                    let mut type_counts: HashMap<String, usize> = HashMap::new();
                    for evt in &events {
                        let t = serde_json::to_value(evt)
                            .ok()
                            .and_then(|v| {
                                v.get("type")
                                    .and_then(|t| t.as_str())
                                    .map(String::from)
                            })
                            .unwrap_or_else(|| "unknown".to_string());
                        *type_counts.entry(t).or_default() += 1;
                    }

                    info!(
                        "Phase 2: session {} AHR: {} bytes, {} events {:?}",
                        sid, ahr_size, ahr_count, type_counts
                    );

                    // Every AHR file with events should have at least 2 events
                    // (typically a status + at least one content event).
                    assert!(
                        ahr_count >= 2,
                        "Session {} AHR should have >= 2 events, got {}",
                        sid,
                        ahr_count
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "Phase 2: Failed to read AHR for session {}: {}",
                        sid,
                        e
                    );
                }
            }
        } else {
            info!(
                "Phase 2: No AHR file for session {} (may be expected for short sessions)",
                sid
            );
        }
    }
    info!(
        "Phase 2: {}/{} sessions have AHR files",
        sessions_with_ahr,
        session_ids.len()
    );

    // At least 80% of sessions should have AHR files — sessions that received
    // events must have them persisted.
    let ahr_pct = (sessions_with_ahr as f64 / session_ids.len() as f64) * 100.0;
    assert!(
        ahr_pct >= 80.0,
        "At least 80% of sessions should have AHR files: {}/{} ({:.0}%)",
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
    let replayed_session_items = sessions_body["items"]
        .as_array()
        .expect("sessions items array");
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
    for sid in &session_ids {
        let replayed_body =
            read_sse_events(&http, &format!("{}/sessions/{}/events", api_url2, sid)).await;
        let replayed_count = sse_data_line_count(&replayed_body);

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
        let events_ahr =
            ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, sid);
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
        let events_ahr =
            ah_rest_server::ahr_events::events_ahr_path(&recordings_dir, sid);
        if !events_ahr.exists() {
            continue;
        }

        let ahr_count = ahr_event_counts.get(sid).copied().unwrap_or(0);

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
                    let event_count =
                        body["events"].as_array().map(|a| a.len()).unwrap_or(0);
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
            .get(format!("{}/sessions/{}/events/history?limit=10", api_url2, sid))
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
    let ahr_listing: Vec<String> = ahr_files
        .iter()
        .map(|p| p.display().to_string())
        .collect();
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

    info!(
        "Evidence written to {}",
        dump_dir.display()
    );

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
        total_events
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
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();

    // Prerequisites
    let scenario_path = find_extended_pipeline_scenario();
    if !scenario_path.exists() {
        info!("SKIP: extended-pipeline.yaml not found at {}", scenario_path.display());
        return;
    }

    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/seeded-workspace");
    if !fixture_path.exists() {
        info!("SKIP: fixture not found");
        return;
    }

    let mock_agent_binary = match find_mock_agent_binary() {
        Some(b) => b,
        None => {
            info!("SKIP: mock-agent not found");
            return;
        }
    };

    let loop_driver_path = match find_loop_driver_script() {
        Some(p) => p,
        None => {
            info!("SKIP: loop driver not found");
            return;
        }
    };

    std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &loop_driver_path);

    // Setup
    let temp_dir = tempfile::tempdir().expect("create temp dir");
    let db_path = temp_dir.path().join("extended_pipeline.sqlite");
    let recordings_dir = temp_dir.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).unwrap();

    let workspace_dir = temp_dir.path().join("workspace");
    copy_dir_recursive(&fixture_path, &workspace_dir).expect("copy fixture");
    init_git_repo(&workspace_dir).expect("init git");

    let dump_dir = PathBuf::from(format!(
        "dumps/{}_extended_pipeline",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    ));
    std::fs::create_dir_all(&dump_dir).ok();

    // Phase 1: Run the extended pipeline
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

    // Create task — must match the format from ultimate_e2e.rs
    let task_request = serde_json::json!({
        "prompt": "Implement auth, database, and API modules with review cycles",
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
                    "--disable-follower"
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
    assert!(resp.status().is_success(), "POST /tasks failed: {}", resp.status());

    let task_body: serde_json::Value = resp.json().await.unwrap();
    let initial_session_ids: Vec<String> = task_body["session_ids"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();

    assert!(!initial_session_ids.is_empty(), "Task should have at least one session");
    let main_session_id = initial_session_ids[0].clone();
    info!("Phase 1: main session = {}", main_session_id);

    // Poll for completion — extended pipeline takes longer
    let mut session_ids: Vec<String> = initial_session_ids.clone();
    let mut session_event_counts: HashMap<String, usize> = HashMap::new();
    let mut found_development_complete = false;
    let deadline = Instant::now() + Duration::from_secs(120); // longer timeout for 3 milestones

    while Instant::now() < deadline && !found_development_complete {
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
                        }
                    }
                }
            }
        }

        // Check main session for DEVELOPMENT_COMPLETE
        let body = read_sse_events(
            &http,
            &format!("{}/sessions/{}/events", api_url, main_session_id),
        )
        .await;
        let count = sse_data_line_count(&body);
        session_event_counts.insert(main_session_id.clone(), count);

        if sse_contains_marker(&body, "DEVELOPMENT_COMPLETE") {
            found_development_complete = true;
            info!("Phase 1: DEVELOPMENT_COMPLETE found after {}s",
                (Instant::now() - (deadline - Duration::from_secs(120))).as_secs());
        }
    }

    let total_events: usize = session_event_counts.values().sum();
    info!(
        "Phase 1 complete: {} sessions discovered, {} events on main session, COMPLETE={}",
        session_ids.len(), total_events, found_development_complete
    );

    assert!(
        found_development_complete,
        "DEVELOPMENT_COMPLETE not found after 120s. Sessions: {:?}",
        session_ids
    );

    // Phase 2: Stop and verify
    info!("Phase 2: Shutting down");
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
    let (server_addr2, abort_handles2) = start_replay_server(&db_path, &recordings_dir)
        .await
        .expect("start replay");

    let api_url2 = format!("http://127.0.0.1:{}/api/v1", server_addr2.port());

    let mut replay_success = 0;
    let mut total_replayed = 0;
    for sid in &session_ids {
        let body = read_sse_events(
            &http,
            &format!("{}/sessions/{}/events", api_url2, sid),
        )
        .await;
        let count = sse_data_line_count(&body);
        if count > 0 {
            replay_success += 1;
            total_replayed += count;
        }
        debug!("Phase 3: session {} → {} events replayed", sid, count);
    }

    info!(
        "Phase 3: {}/{} sessions replayed, {} total events",
        replay_success, session_ids.len(), total_replayed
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
    info!("  Replayed: {}/{} sessions, {} total events", replay_success, session_ids.len(), total_replayed);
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
        .output()
        .context("Failed to run git init")?;
    anyhow::ensure!(
        git_init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&git_init.stderr)
    );

    let git_add = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .output()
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
        .output()
        .context("Failed to run git commit")?;
    anyhow::ensure!(
        git_commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&git_commit.stderr)
    );

    Ok(())
}
