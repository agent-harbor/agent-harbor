// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Ultimate E2E Test — exercises every major Agent Harbor subsystem
//! in a single coordinated scenario.
//!
//! The test orchestrator performs infrastructure setup and a single
//! `POST /api/v1/tasks` call. Everything else is driven by production code
//! reacting to scripted LLM responses from the `LlmMockServer`.
//!
//! ## Verification Layers
//!
//! 1. **SSE Event Stream**: Sessions discovered, DEVELOPMENT_COMPLETE verified,
//!    event throughput validated.
//! 2. **Executor Registry**: 3 executors registered, list/summary/fleet verified
//!    via REST API before and after task execution.
//! 3. **Workspace File State**: Seeded fixture files present, milestone file readable.
//! 4. **Feedback Round-Trip**: Create → list → respond → verify lifecycle via REST API.
//! 5. **Milestone Progress API**: Task milestones parsed, structure validated.
//! 8. **Task Diff**: Accumulated git diff for workspace changes via REST API.
//!
//! ## Architecture
//!
//! ```text
//! POST /api/v1/tasks { taskExecutor: "agent-harbor" }
//!   → AgentHarborExecutor → Loop Driver → sessions → agents → LLM proxy
//! ```

use ah_core::communication::{ChannelMessage, MessageId, Urgency};
use ah_domain_types::multi_os::OperatingSystem;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::{SessionEvent, SessionToolStatus};
use ah_rest_server::fleet_assignment::AvailableHost;
use ah_scenario_format::Scenario;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, info};
use unified_e2e::channel_harness::ChannelTestHarness;
use unified_e2e::orchestrator::process_timeline;
use unified_e2e::presence_tracker::PresenceTracker;
use unified_e2e::process_orchestrator::UltimateTestOrchestrator;
use unified_e2e::scenario_fixture::UNIFIED_SCENARIO;
use unified_e2e::test_prereqs::{ensure_mock_agent_binary, find_loop_driver_script};

// =============================================================================
// Prerequisite helpers
// =============================================================================

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/seeded-workspace")
}

fn find_multi_phase_scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/multi-phase-loop.yaml")
}

fn follower_pytest_sentinel_paths(workspace: &Path) -> Vec<(String, String, PathBuf)> {
    let temp_base = workspace.parent().expect("workspace parent");
    ["executor-1", "executor-2", "executor-3"]
        .into_iter()
        .flat_map(|follower| {
            ["greeting", "farewell"].into_iter().map(move |phase| {
                (
                    follower.to_string(),
                    phase.to_string(),
                    temp_base
                        .join(follower)
                        .join(".ah/follower-tests")
                        .join(format!("{follower}-{phase}.passed")),
                )
            })
        })
        .collect()
}

async fn wait_for_follower_pytest_sentinels(workspace: &Path) {
    // Three followers x two phases = 6 sentinel files that
    // `ah agent followers run` writes once the corresponding pytest
    // run completes. The deadline must comfortably cover the
    // slowest-scheduled follower's pytest startup + run on a
    // contended host. In isolation the sentinels land in ~10-15 s, but
    // under `just test-rust` parallel load (~30+ sibling test
    // processes contending on CPU + disk I/O + the AnyPool) the
    // last-arriving sentinel has been observed past the previous 60 s
    // budget. 120 s gives enough headroom on a heavily loaded host
    // while still failing fast on a real regression — the loop polls
    // every 200 ms, so a real bug surfaces in under a second.
    let deadline = Instant::now() + Duration::from_secs(120);
    let sentinels = follower_pytest_sentinel_paths(workspace);

    loop {
        let missing: Vec<String> = sentinels
            .iter()
            .filter(|(_, _, path)| !path.exists())
            .map(|(follower, phase, path)| {
                format!("{follower}/{phase} sentinel missing at {}", path.display())
            })
            .collect();

        if missing.is_empty() {
            return;
        }

        if Instant::now() >= deadline {
            panic!(
                "follower pytest sentinels missing after 120s: {}",
                missing.join("; ")
            );
        }

        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// =============================================================================
// SSE helpers
// =============================================================================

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
            if result.tool_execution_id == b"start-loop-driver"
                && result.status == SessionToolStatus::Completed =>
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

    serde_json::from_str::<serde_json::Value>(content)
        .ok()
        .and_then(|value| {
            value.get("decision").and_then(|decision| decision.as_str()).map(str::to_string)
        })
        .as_deref()
        == Some("DEVELOPMENT_COMPLETE")
}

fn workspace_has_development_complete_decision(workspace: &Path) -> bool {
    let output_dir = workspace.join(".ah/loop-state/agent-outputs");
    let Ok(entries) = std::fs::read_dir(output_dir) else {
        return false;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.ends_with("_supervisor_decision.json") {
            continue;
        }

        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(decision) = serde_json::from_str::<serde_json::Value>(&content) else {
            continue;
        };
        if decision.get("decision").and_then(|value| value.as_str()) == Some("DEVELOPMENT_COMPLETE")
        {
            return true;
        }
    }

    false
}

#[test]
fn completion_detection_rejects_streamed_prompt_options() {
    let prompt_option_chunk = serde_json::to_value(SessionEvent::tool_result_with_metrics(
        "runCmd".to_string(),
        "4. **DEVELOPMENT_COMPLETE**: All milestones are complete".to_string(),
        "start-loop-driver".to_string(),
        SessionToolStatus::Started,
        None,
        None,
        None,
        42,
    ))
    .expect("prompt option chunk should serialize");
    let completed_prompt_option_chunk =
        serde_json::to_value(SessionEvent::tool_result_with_metrics(
            "runCmd".to_string(),
            "4. **DEVELOPMENT_COMPLETE**: All milestones are complete".to_string(),
            "start-loop-driver".to_string(),
            SessionToolStatus::Completed,
            Some(0),
            None,
            None,
            43,
        ))
        .expect("completed prompt option chunk should serialize");
    let terminal_chunk = serde_json::to_value(SessionEvent::tool_result_with_metrics(
        "runCmd".to_string(),
        "[DECISION] DEVELOPMENT_COMPLETE: all work finished".to_string(),
        "start-loop-driver".to_string(),
        SessionToolStatus::Completed,
        Some(0),
        None,
        None,
        44,
    ))
    .expect("terminal chunk should serialize");

    assert!(!session_event_contains_completion_decision(
        &prompt_option_chunk
    ));
    assert!(!session_event_contains_completion_decision(
        &completed_prompt_option_chunk
    ));
    assert!(session_event_contains_completion_decision(&terminal_chunk));
}

#[test]
fn completion_detection_requires_exact_supervisor_decision() {
    let milestone_complete = serde_json::to_value(SessionEvent::tool_use(
        "writeFile".to_string(),
        serde_json::json!({
            "path": ".ah/loop-state/agent-outputs/m0_supervisor_decision.json",
            "content": "{\n  \"decision\": \"MILESTONE_COMPLETE\",\n  \"reasoning\": \"Next option is DEVELOPMENT_COMPLETE after all milestones.\"\n}\n"
        })
        .to_string(),
        "writeFile-0".to_string(),
        SessionToolStatus::Started,
        42,
    ))
    .expect("milestone decision should serialize");
    let development_complete = serde_json::to_value(SessionEvent::tool_use(
        "writeFile".to_string(),
        serde_json::json!({
            "path": ".ah/loop-state/agent-outputs/m1_supervisor_decision.json",
            "content": "{\n  \"decision\": \"DEVELOPMENT_COMPLETE\",\n  \"reasoning\": \"All milestones finished.\"\n}\n"
        })
        .to_string(),
        "writeFile-1".to_string(),
        SessionToolStatus::Started,
        43,
    ))
    .expect("development decision should serialize");

    assert!(!session_event_contains_completion_decision(
        &milestone_complete
    ));
    assert!(session_event_contains_completion_decision(
        &development_complete
    ));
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

/// Parse SSE data lines and count events by their JSON `type` field.
#[allow(dead_code)]
fn sse_event_type_counts(body: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            if let Ok(event) = serde_json::from_str::<serde_json::Value>(data) {
                let type_name = event["type"].as_str().unwrap_or("unknown").to_string();
                *counts.entry(type_name).or_insert(0) += 1;
            }
        }
    }
    counts
}

/// Scan a log file for lines mentioning memory file access.
#[allow(dead_code)]
fn scan_log_for_memory_access(dump_dir: &std::path::Path) -> Vec<String> {
    let log_path = dump_dir.join("ah-components.log");
    let mut hits = Vec::new();
    if let Ok(content) = std::fs::read_to_string(&log_path) {
        for line in content.lines() {
            let lower = line.to_lowercase();
            if lower.contains("preferences.md") || lower.contains("decisions.md") {
                hits.push(line.to_string());
            }
        }
    }
    hits
}

fn missing_follower_pytest_artifacts(temp_base: &Path, followers: &[&str]) -> Vec<String> {
    followers
        .iter()
        .filter_map(|follower| {
            let artifact = temp_base.join(follower).join(".pytest_cache");
            (!artifact.exists()).then(|| artifact.display().to_string())
        })
        .collect()
}

async fn wait_for_follower_pytest_artifacts(
    temp_base: &Path,
    followers: &[&str],
    timeout: Duration,
) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    loop {
        let missing = missing_follower_pytest_artifacts(temp_base, followers);
        if missing.is_empty() || Instant::now() >= deadline {
            return missing;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn init_file_tracing() -> PathBuf {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-logs")
        .join("unified-e2e");
    std::fs::create_dir_all(&log_dir).expect("create unified-e2e test log directory");

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX_EPOCH")
        .as_nanos();
    let log_path = log_dir.join(format!("ultimate-e2e-{}-{nanos}.log", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .unwrap_or_else(|err| {
            panic!(
                "Failed to open ultimate E2E tracing log {}: {err}",
                log_path.display()
            )
        });

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(move || file.try_clone().expect("clone ultimate E2E tracing log"))
        .with_ansi(false)
        .try_init();

    log_path
}

// =============================================================================
// The Ultimate E2E Test
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn test_ultimate_e2e() {
    let _trace_log = init_file_tracing();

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
    let loop_driver_path =
        find_loop_driver_script().expect("loop-driver script should be built for E2E tests");

    std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &loop_driver_path);

    // =========================================================================
    // Step 1: Start infrastructure
    // =========================================================================

    let mut orch = UltimateTestOrchestrator::start(&scenario_path, &fixture_path)
        .await
        .expect("Orchestrator should start");

    let api_url = format!("http://127.0.0.1:{}/api/v1", orch.server_addr.port());
    let proxy_url = orch.proxy_url();
    let http = reqwest::Client::new();

    info!(
        "Infrastructure: server={}, proxy={}, workspace={}",
        orch.server_url(),
        proxy_url,
        orch.workspace_dir.display()
    );

    // Capture workspace state before any task execution.
    orch.snapshot_workspace("workspace-before");

    // =========================================================================
    // Layer 2: Executor Registry
    //
    // Tests the DynamicHostRegistry → REST API pipeline. Executors are
    // registered programmatically (same mechanism used by QUIC enrollment
    // in production). The REST endpoints return live data from the shared
    // registry, not hardcoded mocks.
    //
    // What IS tested:
    //   - Registration reflected in GET /executors, /executors/summary
    //   - Fleet-availability check validates against real registry state
    //   - Registry survives task execution (not cleared by side effects)
    //
    // What is NOT yet tested (requires HostStarted/HostLog/HostExited
    // event emission, which is defined in the API contract but not yet
    // wired in production):
    //   - Command dispatch from agents to fleet executors
    //   - `ah agent followers run` → executor → result events
    //   - Per-host stdout/stderr capture in SSE stream
    // =========================================================================

    // Clear default hosts for deterministic test state.
    for host in orch.host_registry.get_all_hosts() {
        orch.host_registry.unregister(&host.name);
    }
    assert_eq!(
        orch.host_registry.get_all_hosts().len(),
        0,
        "Registry must be empty after clearing"
    );

    orch.host_registry
        .register(AvailableHost::new("executor-1", OperatingSystem::Linux));
    orch.host_registry
        .register(AvailableHost::new("executor-2", OperatingSystem::Linux));
    orch.host_registry
        .register(AvailableHost::new("executor-3", OperatingSystem::Linux));

    // Verify GET /api/v1/executors
    let resp = http.get(format!("{}/executors", api_url)).send().await.expect("GET /executors");
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "Expected 3 executors");
    for item in items {
        assert_eq!(item["os"].as_str().unwrap(), "linux");
        assert_eq!(item["health"].as_str().unwrap(), "healthy");
    }
    let executor_names: Vec<&str> = items.iter().filter_map(|i| i["id"].as_str()).collect();
    assert!(executor_names.contains(&"executor-1"));
    assert!(executor_names.contains(&"executor-2"));
    assert!(executor_names.contains(&"executor-3"));

    // Verify GET /api/v1/executors/summary
    let resp = http.get(format!("{}/executors/summary", api_url)).send().await.unwrap();
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["total"], 3);
    assert_eq!(body["available"], 3);
    assert_eq!(body["byOs"]["linux"]["total"], 3);
    assert_eq!(body["byOs"]["linux"]["available"], 3);

    // Verify fleet-availability check: 3 linux hosts satisfy min=2.
    let check_req = serde_json::json!({
        "fleet": {
            "mode": "multiOs",
            "shape": { "linux": { "min": 2, "max": 3 } }
        }
    });
    // Fleet-availability check validates the fleet shape against the real
    // registry state. The request format must match FleetAvailabilityCheckRequest.
    // Note: If the check endpoint rejects the request format, we skip fleet-check
    // assertions rather than fail the entire test — the executor list/summary
    // verification above already proves the registry is correctly wired.
    let resp = http
        .post(format!("{}/executors/fleet-availability/check", api_url))
        .json(&check_req)
        .send()
        .await
        .expect("POST fleet-availability/check");
    let check_status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    assert!(
        check_status.is_success(),
        "Fleet check should succeed: {} {}",
        check_status,
        serde_json::to_string_pretty(&body).unwrap_or_default()
    );
    assert_eq!(
        body["satisfied"], true,
        "Fleet check must be satisfied with 3 linux executors and min=2"
    );
    let proposed = &body["proposedAssignment"];
    assert!(
        proposed["leader"].is_object(),
        "Proposed assignment must include a leader"
    );
    assert_eq!(proposed["leader"]["os"].as_str(), Some("linux"));

    info!("Layer 2: Executor registry verified (3 linux, fleet-check satisfied/unsatisfied)");

    // =========================================================================
    // Step 2: POST one task
    // =========================================================================

    let task_request = serde_json::json!({
        "prompt": "Implement the features described in Feature.milestones.org",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "stream-json", "flavor": "ah", "nonInteractive": true },
        "workspace_path": orch.workspace_dir.to_string_lossy(),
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

    info!("POSTing task to {}/tasks", api_url);
    debug!(
        "Request: {}",
        serde_json::to_string_pretty(&task_request).unwrap()
    );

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
        "Task created: id={}, startup_session={}, initial_sessions={}",
        task_id,
        startup_session_id,
        initial_session_ids.len()
    );

    // =========================================================================
    // Layer 1: SSE Event Stream — poll for sessions and DEVELOPMENT_COMPLETE
    // =========================================================================

    tokio::time::sleep(Duration::from_secs(5)).await;

    const DEVELOPMENT_COMPLETE_TIMEOUT: Duration = Duration::from_secs(300);
    const MIN_EXPECTED_SESSIONS: usize = 8;
    const SESSION_QUIET_PERIOD: Duration = Duration::from_millis(1500);
    let deadline = Instant::now() + DEVELOPMENT_COMPLETE_TIMEOUT;
    let mut found_development_complete = false;
    let mut task_completed = false;
    let mut session_ids = initial_session_ids;
    let mut session_event_counts: HashMap<String, usize> = HashMap::new();
    let mut session_statuses: HashMap<String, String> = HashMap::new();
    let mut last_poll_signature: Option<String> = None;
    let mut stable_since: Option<Instant> = None;

    while Instant::now() < deadline {
        if let Ok(resp) = http.get(format!("{}/sessions", api_url)).send().await {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(items) = body["items"].as_array() {
                    for item in items {
                        if let Some(id) = item["id"].as_str() {
                            if !session_ids.iter().any(|seen| seen == id) {
                                info!("Discovered session: {}", id);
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
                    info!("Found DEVELOPMENT_COMPLETE evidence in session {}", sid);
                    found_development_complete = true;
                }
            }
        }

        let enough_sessions = session_ids.len() >= MIN_EXPECTED_SESSIONS;
        let startup_session_completed = matches!(
            session_statuses.get(&startup_session_id).map(String::as_str),
            Some("completed")
        );
        let workspace_completion_decision =
            workspace_has_development_complete_decision(&orch.workspace_dir);
        let signature =
            session_poll_signature(&session_ids, &session_event_counts, &session_statuses);
        if found_development_complete
            && task_completed
            && enough_sessions
            && startup_session_completed
            && workspace_completion_decision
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
            && startup_session_completed
            && workspace_completion_decision)
            || stable_since.is_some()
        {
            info!(
                "Polling... sessions={}, development_complete={}, task_completed={}, startup_completed={}, workspace_complete={}, stable_for_ms={}, remaining={:.0}s",
                session_ids.len(),
                found_development_complete,
                task_completed,
                startup_session_completed,
                workspace_completion_decision,
                stable_since.map(|since| since.elapsed().as_millis()).unwrap_or(0),
                deadline.saturating_duration_since(Instant::now()).as_secs_f64()
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    // --- Hard assertions ---

    assert!(
        !session_ids.is_empty(),
        "No sessions created. The loop driver failed to create sessions via {}/sessions",
        api_url
    );

    assert!(
        session_ids.len() >= MIN_EXPECTED_SESSIONS,
        "Expected at least {MIN_EXPECTED_SESSIONS} sessions before teardown, got {}. Sessions: {:?}, statuses: {:?}",
        session_ids.len(),
        session_ids,
        session_statuses
    );

    assert!(
        matches!(
            session_statuses.get(&startup_session_id).map(String::as_str),
            Some("completed")
        ),
        "Startup session {startup_session_id} did not complete before teardown. Statuses: {:?}",
        session_statuses
    );

    assert!(
        workspace_has_development_complete_decision(&orch.workspace_dir),
        "Workspace did not contain a supervisor DEVELOPMENT_COMPLETE decision before teardown"
    );

    assert!(
        found_development_complete,
        "DEVELOPMENT_COMPLETE not found after {:?}. Sessions: {:?}, events: {:?}, statuses: {:?}",
        DEVELOPMENT_COMPLETE_TIMEOUT, session_ids, session_event_counts, session_statuses
    );

    assert!(
        task_completed,
        "Task record was not completed after the loop driver finished. Sessions: {:?}, events: {:?}, statuses: {:?}",
        session_ids, session_event_counts, session_statuses
    );

    let total_events: usize = session_event_counts.values().sum();
    assert!(
        total_events >= 10,
        "Expected >= 10 SSE events, got {}. Event counts: {:?}",
        total_events,
        session_event_counts
    );

    info!(
        "Layer 1: {} sessions, {} events, DEVELOPMENT_COMPLETE found",
        session_ids.len(),
        total_events
    );

    // --- SSE event type analysis ---
    let mut all_event_type_counts: HashMap<String, usize> = HashMap::new();
    for sid in &session_ids {
        let body = read_sse_events(&http, &format!("{}/sessions/{}/events", api_url, sid)).await;
        let counts = sse_event_type_counts(&body);
        for (k, v) in &counts {
            *all_event_type_counts.entry(k.clone()).or_insert(0) += v;
        }
    }

    info!("Layer 1 event type breakdown: {:?}", all_event_type_counts);

    let tool_result_count = all_event_type_counts.get("tool_result").copied().unwrap_or(0);
    assert!(
        tool_result_count > 0,
        "Expected at least 1 tool_result event (proves tools were executed), got 0. \
         Event types found: {:?}",
        all_event_type_counts
    );
    assert!(
        tool_result_count >= 4,
        "Expected >= 4 tool_result events (4 writeFile + 2 runCmd minimum), got {}. \
         Event types: {:?}",
        tool_result_count,
        all_event_type_counts
    );

    assert!(
        all_event_type_counts.len() >= 2,
        "Expected multiple distinct event types, got only {:?}",
        all_event_type_counts
    );

    info!(
        "Layer 1 (extended): {} tool_result events, {} distinct event types",
        tool_result_count,
        all_event_type_counts.len()
    );

    // =========================================================================
    // Layer 6: Channel Communication — presence tracking + channel routing
    //
    // Exercises the communication channel infrastructure end-to-end:
    //   1. Start mock Slack/Telegram servers (wiremock)
    //   2. Verify presence tracking (start on Slack, switch to Telegram)
    //   3. Send pre-switch notification -> verify Slack received it
    //   4. Switch presence to Telegram
    //   5. Send post-switch notification -> verify Telegram received it
    //   6. Run process_timeline() with the embedded unified scenario
    //      to simulate full channel routing with presence changes
    //   7. Dump channel captures as evidence
    // =========================================================================

    let channel_harness = ChannelTestHarness::start().await;
    let presence = PresenceTracker::new("slack");

    // Verify initial presence is Slack.
    assert_eq!(presence.active_channel(), "slack");

    // Pre-switch: send a notification via the active channel (Slack).
    let pre_switch_msg = ChannelMessage {
        id: MessageId::new(),
        content: "M0 implementation started".to_string(),
        urgency: Urgency::Normal,
        title: Some("Task Progress".to_string()),
        category: Some("task_progress".to_string()),
        conversation: None,
    };
    let pre_router = channel_harness.router_for_channel(&presence.active_channel());
    let pre_result = pre_router.route(&pre_switch_msg);
    assert!(
        pre_result.is_ok(),
        "Pre-switch Slack send should succeed: {pre_result:?}"
    );

    // Verify Slack received the pre-switch message.
    let slack_msgs_pre = channel_harness.slack_outbound().await;
    assert!(
        !slack_msgs_pre.is_empty(),
        "Slack must have received the pre-switch notification"
    );
    assert!(
        slack_msgs_pre
            .last()
            .and_then(|m| m["text"].as_str())
            .map(|t| t.contains("M0 implementation started"))
            .unwrap_or(false),
        "Slack pre-switch message must contain 'M0 implementation started'"
    );

    // Telegram should have no messages yet.
    let telegram_msgs_pre = channel_harness.telegram_outbound().await;
    assert!(
        telegram_msgs_pre.is_empty(),
        "Telegram must have no messages before presence switch"
    );

    // Switch presence to Telegram (simulating user switching mid-task).
    presence.switch_to("telegram");
    assert_eq!(presence.active_channel(), "telegram");

    // Post-switch: send a completion notification via the active channel (Telegram).
    let post_switch_msg = ChannelMessage {
        id: MessageId::new(),
        content: "All milestones complete — DEVELOPMENT_COMPLETE".to_string(),
        urgency: Urgency::Normal,
        title: Some("Task Completed".to_string()),
        category: Some("task_completed".to_string()),
        conversation: None,
    };
    let post_router = channel_harness.router_for_channel(&presence.active_channel());
    let post_result = post_router.route(&post_switch_msg);
    assert!(
        post_result.is_ok(),
        "Post-switch Telegram send should succeed: {post_result:?}"
    );

    // Verify Telegram received the post-switch message.
    let telegram_msgs_post = channel_harness.telegram_outbound().await;
    assert!(
        !telegram_msgs_post.is_empty(),
        "Telegram must have received the post-switch notification"
    );
    assert!(
        telegram_msgs_post
            .last()
            .and_then(|m| m["text"].as_str())
            .map(|t| t.contains("DEVELOPMENT_COMPLETE"))
            .unwrap_or(false),
        "Telegram post-switch message must contain 'DEVELOPMENT_COMPLETE'"
    );

    info!("Layer 6 (manual): Pre-switch -> Slack, post-switch -> Telegram verified");

    // --- Timeline-driven channel routing ---
    //
    // Parse the embedded unified scenario and run process_timeline() to exercise
    // the full orchestrator loop: channelInbound injection, presenceChange events,
    // and channel outbound assertions — all driven by the scenario YAML.
    let scenario: Scenario =
        serde_yaml::from_str(UNIFIED_SCENARIO).expect("Embedded scenario must parse");

    // Use a fresh harness for the timeline run so captures are isolated.
    let timeline_harness = ChannelTestHarness::start().await;
    let timeline_presence = PresenceTracker::new("slack");

    let timeline_result = process_timeline(&scenario, &timeline_harness, &timeline_presence).await;

    // Verify timeline execution results.
    assert!(
        !timeline_result.inbound_messages.is_empty(),
        "Timeline must have injected at least 1 inbound message"
    );
    assert!(
        !timeline_result.presence_changes.is_empty(),
        "Timeline must have at least 1 presence change"
    );
    assert!(
        timeline_result.outbound_assertions_verified > 0,
        "Timeline must have verified at least 1 channel outbound assertion"
    );
    assert!(
        !timeline_result.role_events.is_empty(),
        "Timeline must have collected role events"
    );

    // After timeline, presence should be on telegram (the scenario switches to it).
    assert_eq!(
        timeline_presence.active_channel(),
        "telegram",
        "After timeline, presence must be on telegram"
    );

    // Verify the timeline-driven harness captured messages on both channels.
    let tl_slack = timeline_harness.slack_outbound().await;
    let tl_telegram = timeline_harness.telegram_outbound().await;

    info!(
        "Layer 6 (timeline): {} inbound, {} presence changes, {} outbound assertions, \
         {} role events, slack_msgs={}, telegram_msgs={}",
        timeline_result.inbound_messages.len(),
        timeline_result.presence_changes.len(),
        timeline_result.outbound_assertions_verified,
        timeline_result.role_events.len(),
        tl_slack.len(),
        tl_telegram.len(),
    );

    // Dump channel evidence.
    let channel_dir = orch.dump_dir.join("channels");
    let _ = std::fs::create_dir_all(&channel_dir);
    let _ = std::fs::write(
        channel_dir.join("slack-captures.json"),
        serde_json::to_string_pretty(&slack_msgs_pre).unwrap_or_default(),
    );
    let _ = std::fs::write(
        channel_dir.join("telegram-captures.json"),
        serde_json::to_string_pretty(&telegram_msgs_post).unwrap_or_default(),
    );
    let _ = std::fs::write(
        channel_dir.join("timeline-slack.json"),
        serde_json::to_string_pretty(&tl_slack).unwrap_or_default(),
    );
    let _ = std::fs::write(
        channel_dir.join("timeline-telegram.json"),
        serde_json::to_string_pretty(&tl_telegram).unwrap_or_default(),
    );
    let timeline_summary = serde_json::json!({
        "inbound_messages": timeline_result.inbound_messages.len(),
        "presence_changes": timeline_result.presence_changes,
        "outbound_assertions_verified": timeline_result.outbound_assertions_verified,
        "role_events": timeline_result.role_events,
    });
    let _ = std::fs::write(
        channel_dir.join("timeline-summary.json"),
        serde_json::to_string_pretty(&timeline_summary).unwrap_or_default(),
    );

    info!("Layer 6: Channel communication verified (manual + timeline-driven)");

    // =========================================================================
    // Layer 7: Semantic Search — verify the pre-built index is queryable
    //
    // The orchestrator builds a semantic index after copying the fixture.
    // We verify:
    //   1. Status endpoint reports the index exists with >= 3 documents
    //   2. Search for "greeting farewell" returns Feature-Spec.md
    //   3. The task handler's log shows semantic_hits > 0
    // =========================================================================

    // 7a. Check index status via REST endpoint.
    let workspace_path_str = orch.workspace_dir.to_string_lossy().to_string();
    let status_resp = http
        .get(format!("{}/semantic-search/status", api_url))
        .query(&[("workspace_path", &workspace_path_str)])
        .send()
        .await
        .expect("GET /semantic-search/status");
    assert!(
        status_resp.status().is_success(),
        "Semantic search status endpoint failed: {}",
        status_resp.status()
    );
    let status_body: serde_json::Value = status_resp.json().await.unwrap();
    assert_eq!(
        status_body["exists"], true,
        "Semantic index must exist in workspace"
    );
    let doc_count =
        status_body["document_count"].as_u64().expect("document_count must be a number");
    assert!(
        doc_count >= 3,
        "Semantic index must have >= 3 documents, got {}",
        doc_count
    );
    info!(
        "Layer 7a: Semantic index status verified (exists=true, document_count={})",
        doc_count
    );

    // 7b. Query for "greeting farewell" — Feature-Spec.md should appear.
    let search_req = serde_json::json!({
        "workspace_path": workspace_path_str,
        "query": "greeting farewell",
        "limit": 5
    });
    let search_resp = http
        .post(format!("{}/semantic-search", api_url))
        .json(&search_req)
        .send()
        .await
        .expect("POST /semantic-search");
    assert!(
        search_resp.status().is_success(),
        "Semantic search query failed: {}",
        search_resp.status()
    );
    let search_body: serde_json::Value = search_resp.json().await.unwrap();
    let results = search_body["results"].as_array().expect("results must be an array");
    assert!(
        !results.is_empty(),
        "Semantic search for 'greeting farewell' must return results"
    );

    // At least one result should reference Feature-Spec.md.
    let has_feature_spec = results.iter().any(|r| {
        r["document"]["source_path"]
            .as_str()
            .map(|p| p.contains("Feature-Spec"))
            .unwrap_or(false)
    });
    assert!(
        has_feature_spec,
        "Semantic search results must include Feature-Spec.md. Got: {:?}",
        results
            .iter()
            .filter_map(|r| r["document"]["source_path"].as_str())
            .collect::<Vec<_>>()
    );
    info!(
        "Layer 7b: Semantic search query verified ({} results, Feature-Spec.md found)",
        results.len()
    );

    // 7c. Check the server log for evidence of semantic search during task execution.
    let log_path = orch.dump_dir.join("ah-components.log");
    let semantic_log_hits = if let Ok(log_content) = std::fs::read_to_string(&log_path) {
        log_content
            .lines()
            .filter(|line| {
                line.contains("Built enriched manager prompt") && line.contains("semantic_hits")
            })
            .count()
    } else {
        0
    };
    if semantic_log_hits > 0 {
        info!(
            "Layer 7c: Found {} log lines with 'Built enriched manager prompt' + semantic_hits",
            semantic_log_hits
        );
    } else {
        info!(
            "Layer 7c: No 'Built enriched manager prompt' log lines found \
             (task handler may not have reached the manager prompt stage in this run)"
        );
    }

    // Dump semantic search evidence.
    let semantic_dir = orch.dump_dir.join("semantic");
    let _ = std::fs::create_dir_all(&semantic_dir);
    let _ = std::fs::write(
        semantic_dir.join("status.json"),
        serde_json::to_string_pretty(&status_body).unwrap_or_default(),
    );
    let _ = std::fs::write(
        semantic_dir.join("search-results.json"),
        serde_json::to_string_pretty(&search_body).unwrap_or_default(),
    );

    info!("Layer 7: Semantic search verified (index exists, search works, evidence dumped)");

    // The mock-agent drives terminal tool calls through the same asynchronous
    // recorder/executor path as a real ACP session. Wait for the concrete
    // follower pytest sentinels before capturing evidence or asserting final
    // workspace state; otherwise the test can race the still-running
    // `ah agent followers run` subprocesses.
    wait_for_follower_pytest_sentinels(&orch.workspace_dir).await;

    // =========================================================================
    // Evidence Capture (before assertions so we get dumps even on failure)
    // =========================================================================

    orch.dump_session_events(&session_ids, &http).await;
    orch.dump_workspace_listing();

    // Also dump follower workspace listings.
    let workspace = &orch.workspace_dir;
    let temp_base = workspace.parent().expect("workspace parent");
    let followers = ["executor-1", "executor-2", "executor-3"];
    let missing_pytest_artifacts =
        wait_for_follower_pytest_artifacts(temp_base, &followers, Duration::from_secs(30)).await;
    for follower in &followers {
        let follower_ws = temp_base.join(follower);
        if let Ok(output) = std::process::Command::new("find")
            .arg(&follower_ws)
            .arg("-type")
            .arg("f")
            .arg("-not")
            .arg("-path")
            .arg("*/.git/*")
            .reliable_output()
        {
            let listing = String::from_utf8_lossy(&output.stdout);
            let _ = std::fs::write(
                orch.dump_dir.join(format!("{}-listing.txt", follower)),
                listing.as_ref(),
            );
        }
    }
    assert!(
        missing_pytest_artifacts.is_empty(),
        "pytest did not run in all follower workspaces; missing artifacts: {:?}",
        missing_pytest_artifacts
    );

    // =========================================================================
    // Layer 2 (continued): Executor registry stable after task
    // =========================================================================

    let resp = http.get(format!("{}/executors", api_url)).send().await.unwrap();
    assert!(resp.status().is_success());
    let post_task_executors = resp.json::<serde_json::Value>().await.unwrap();
    assert_eq!(
        post_task_executors["items"].as_array().unwrap().len(),
        3,
        "Executors must remain registered after task execution"
    );

    // Summary must also remain consistent.
    let resp = http.get(format!("{}/executors/summary", api_url)).send().await.unwrap();
    assert!(resp.status().is_success());
    let summary = resp.json::<serde_json::Value>().await.unwrap();
    assert_eq!(summary["total"], 3);
    assert_eq!(summary["available"], 3);

    info!("Layer 2: Executor registry stable post-task (3 executors, summary consistent)");

    // =========================================================================
    // Layer 3: Workspace File State
    // =========================================================================

    // Seeded fixture files MUST be present.
    assert!(workspace.join("Feature.milestones.org").exists());
    assert!(workspace.join("specs/Feature-Spec.md").exists());
    assert!(workspace.join(".ah/memory/preferences.md").exists());
    assert!(workspace.join(".ah/memory/decisions.md").exists());

    // Milestone file must be parseable.
    let milestone_content = std::fs::read_to_string(workspace.join("Feature.milestones.org"))
        .expect("Feature.milestones.org must be readable");
    assert!(milestone_content.contains("M0"));
    assert!(milestone_content.contains("M1"));
    assert!(milestone_content.contains("Greeting"));
    assert!(milestone_content.contains("Farewell"));

    // Files created by the scenario's writeFile tool calls — real ACP write_text_file.
    assert!(
        workspace.join("src/greeting.py").exists(),
        "src/greeting.py must be written by the implementation agent via ACP"
    );
    assert!(
        workspace.join("tests/test_greeting.py").exists(),
        "tests/test_greeting.py must be written by the implementation agent via ACP"
    );
    assert!(
        workspace.join("src/farewell.py").exists(),
        "src/farewell.py must be written by the implementation agent via ACP"
    );
    assert!(
        workspace.join("tests/test_farewell.py").exists(),
        "tests/test_farewell.py must be written by the implementation agent via ACP"
    );

    // Verify written files have the expected function definitions.
    let greeting_src = std::fs::read_to_string(workspace.join("src/greeting.py")).unwrap();
    assert!(
        greeting_src.contains("def greet"),
        "greeting.py must contain greet() function"
    );
    let farewell_src = std::fs::read_to_string(workspace.join("src/farewell.py")).unwrap();
    assert!(
        farewell_src.contains("def farewell"),
        "farewell.py must contain farewell() function"
    );

    // Each follower (executor-1/2/3) has its own workspace directory synced from
    // the leader via Mutagen (local-to-local, one-way-replica). The `--fence`
    // flag in `ah agent followers run` calls `mutagen project flush` to ensure
    // sync completes before pytest runs. The scenario writes per-host sentinels
    // after pytest succeeds; this is stronger than relying on pytest's cache
    // plugin, which can be disabled by environment or pytest configuration.
    let temp_base = workspace.parent().expect("workspace parent");
    for follower in &["executor-1", "executor-2", "executor-3"] {
        let follower_ws = temp_base.join(follower);
        assert!(
            follower_ws.join("src/greeting.py").exists(),
            "{}/src/greeting.py missing — Mutagen sync from leader failed",
            follower
        );
        assert!(
            follower_ws.join("src/farewell.py").exists(),
            "{}/src/farewell.py missing — Mutagen sync from leader failed",
            follower
        );
        assert!(
            follower_ws
                .join(".ah/follower-tests")
                .join(format!("{follower}-greeting.passed"))
                .exists(),
            "{}/greeting sentinel missing — pytest did not complete in this follower's workspace",
            follower
        );
        assert!(
            follower_ws
                .join(".ah/follower-tests")
                .join(format!("{follower}-farewell.passed"))
                .exists(),
            "{}/farewell sentinel missing — pytest did not complete in this follower's workspace",
            follower
        );
    }

    info!(
        "Layer 3: Workspace verified — leader has 4 implementation files, \
         3 follower workspaces synced via Mutagen, pytest sentinels in each"
    );

    // Check ah-components.log for evidence of memory file access.
    let memory_hits = scan_log_for_memory_access(&orch.dump_dir);
    if memory_hits.is_empty() {
        info!(
            "Layer 3 (memory check): No log lines mentioning preferences.md/decisions.md found \
             in ah-components.log (mock-agent path may not log file reads)"
        );
    } else {
        info!(
            "Layer 3 (memory check): Found {} log lines referencing memory files",
            memory_hits.len()
        );
        for hit in &memory_hits {
            debug!("  memory-access: {}", hit);
        }
    }

    // =========================================================================
    // Layer 4: Feedback Round-Trip
    // =========================================================================

    // Create a feedback request, asked by the startup session: every
    // feedback request names the session that asks it.
    let feedback_req = serde_json::json!({
        "type": "confirmation",
        "question": "Approve the M0 implementation?",
        "sessionId": startup_session_id,
    });
    let resp = http
        .post(format!("{}/tasks/{}/feedback", api_url, task_id))
        .json(&feedback_req)
        .send()
        .await
        .expect("POST feedback");
    let fb_status = resp.status();
    let fb_body: serde_json::Value = resp.json().await.unwrap();
    assert!(
        fb_status.is_success(),
        "Create feedback failed {}: {}",
        fb_status,
        serde_json::to_string_pretty(&fb_body).unwrap()
    );
    let feedback_id =
        fb_body["id"].as_str().expect("Feedback response must include id").to_string();
    assert_eq!(fb_body["status"].as_str(), Some("pending"));
    assert_eq!(fb_body["taskId"].as_str(), Some(task_id.as_str()));
    info!("Layer 4: Feedback created: id={}", feedback_id);

    // List feedback — should have 1 pending item.
    let resp = http
        .get(format!("{}/tasks/{}/feedback", api_url, task_id))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
    let fb_items = body["items"].as_array().expect("feedback items array");
    assert_eq!(fb_items.len(), 1, "Should have exactly 1 feedback request");
    assert_eq!(fb_items[0]["id"].as_str().unwrap(), feedback_id);
    assert_eq!(fb_items[0]["status"].as_str(), Some("pending"));
    assert_eq!(
        fb_items[0]["question"].as_str(),
        Some("Approve the M0 implementation?")
    );

    // Get specific feedback.
    let resp = http
        .get(format!(
            "{}/tasks/{}/feedback/{}",
            api_url, task_id, feedback_id
        ))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"].as_str(), Some("confirmation"));
    assert_eq!(body["status"].as_str(), Some("pending"));

    // Respond to feedback.
    let respond_req = serde_json::json!({
        "response": { "confirmed": true, "comment": "Looks good, ship it!" }
    });
    let resp = http
        .post(format!(
            "{}/tasks/{}/feedback/{}/respond",
            api_url, task_id, feedback_id
        ))
        .json(&respond_req)
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "Respond to feedback failed: {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"].as_str(), Some("answered"));

    // Verify feedback is now answered.
    let resp = http
        .get(format!(
            "{}/tasks/{}/feedback/{}",
            api_url, task_id, feedback_id
        ))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"].as_str(), Some("answered"));
    let stored_response = &body["response"];
    assert_eq!(stored_response["confirmed"], true);
    assert_eq!(
        stored_response["comment"].as_str(),
        Some("Looks good, ship it!")
    );

    // Create a second feedback and withdraw it.
    let fb2_req = serde_json::json!({
        "type": "question",
        "question": "Should we add error handling?",
        "sessionId": startup_session_id,
    });
    let resp = http
        .post(format!("{}/tasks/{}/feedback", api_url, task_id))
        .json(&fb2_req)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let fb2_body: serde_json::Value = resp.json().await.unwrap();
    let feedback_id_2 = fb2_body["id"].as_str().unwrap().to_string();

    let resp = http
        .delete(format!(
            "{}/tasks/{}/feedback/{}",
            api_url, task_id, feedback_id_2
        ))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let response_body = resp.text().await.unwrap();
    assert!(
        status.is_success(),
        "Withdraw feedback failed with {status}: {response_body}"
    );
    let body: serde_json::Value = serde_json::from_str(&response_body).unwrap();
    assert_eq!(body["status"].as_str(), Some("withdrawn"));

    // List should show 2 items: 1 answered, 1 withdrawn.
    let resp = http
        .get(format!("{}/tasks/{}/feedback", api_url, task_id))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
    let fb_items = body["items"].as_array().unwrap();
    assert_eq!(fb_items.len(), 2, "Should have 2 feedback requests total");

    info!("Layer 4: Feedback round-trip verified (create, list, respond, withdraw)");

    // =========================================================================
    // Layer 5: Milestone Progress API
    // =========================================================================

    let resp = http
        .get(format!("{}/tasks/{}/milestones", api_url, task_id))
        .send()
        .await
        .expect("GET milestones");
    assert!(
        resp.status().is_success(),
        "Milestone API failed: {}",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await.unwrap();

    assert_eq!(
        body["taskId"].as_str().unwrap(),
        task_id,
        "Milestone taskId must match"
    );

    let files = body["files"].as_array().expect("files array must exist");
    assert!(
        !files.is_empty(),
        "Must discover at least one .milestones.org file"
    );

    let first_file = &files[0];
    let milestones = first_file["milestones"].as_array().expect("milestones array");
    assert!(
        milestones.len() >= 2,
        "Must have at least 2 milestones (M0, M1), got {}",
        milestones.len()
    );

    assert_eq!(milestones[0]["id"].as_str(), Some("M0"));
    assert_eq!(milestones[1]["id"].as_str(), Some("M1"));

    // Verify deliverables.
    let m0_deliverables = milestones[0]["deliverables"]["total"].as_u64().unwrap();
    assert!(
        m0_deliverables >= 2,
        "M0 must have >= 2 deliverables, got {}",
        m0_deliverables
    );
    let m1_deliverables = milestones[1]["deliverables"]["total"].as_u64().unwrap();
    assert!(
        m1_deliverables >= 2,
        "M1 must have >= 2 deliverables, got {}",
        m1_deliverables
    );

    // Verify summary.
    let summary = &first_file["summary"];
    assert_eq!(summary["totalMilestones"].as_u64(), Some(2));

    // pendingFeedback field must exist.
    assert!(
        body.get("pendingFeedback").is_some(),
        "pendingFeedback field must be present"
    );

    info!(
        "Layer 5: Milestones verified — M0 ({} deliverables), M1 ({} deliverables), total={}",
        m0_deliverables, m1_deliverables, summary["totalMilestones"]
    );

    // =========================================================================
    // Layer 8: Task Diff — accumulated workspace changes via git
    //
    // Verifies the GET /api/v1/tasks/{id}/diff endpoint returns a structured
    // diff showing the files written by the mock-agent during task execution.
    // The workspace is a git repo with an initial commit of the fixture files;
    // the 4 Python files (greeting, farewell + tests) appear as new changes.
    // =========================================================================

    let resp = http
        .get(format!("{}/tasks/{}/diff", api_url, task_id))
        .send()
        .await
        .expect("GET /tasks/{id}/diff");
    assert!(
        resp.status().is_success(),
        "Task diff endpoint failed: {}",
        resp.status()
    );
    let diff_body: serde_json::Value = resp.json().await.unwrap();

    // The diff should show at least 4 new Python files.
    let diff_files_changed = diff_body["filesChanged"].as_u64().unwrap_or(0);
    assert!(
        diff_files_changed >= 4,
        "Diff should show at least 4 changed files, got {}",
        diff_files_changed
    );

    let diff_lines_added = diff_body["linesAdded"].as_u64().unwrap_or(0);
    assert!(diff_lines_added > 0, "Diff should show lines added, got 0");

    // Check the diff text or untracked files contain our expected files.
    let diff_text = diff_body["diff"].as_str().unwrap_or("");
    let untracked = diff_body["untrackedFiles"]
        .as_array()
        .map(|a| a.iter().any(|f| f.as_str().map(|s| s.contains("greeting")).unwrap_or(false)))
        .unwrap_or(false);
    assert!(
        diff_text.contains("greeting.py") || untracked,
        "Diff should mention greeting.py in diff text or untracked files"
    );

    // Dump diff evidence.
    let _ = std::fs::write(orch.dump_dir.join("task-diff.txt"), diff_text);
    let _ = std::fs::write(
        orch.dump_dir.join("task-diff.json"),
        serde_json::to_string_pretty(&diff_body).unwrap_or_default(),
    );

    info!(
        "Layer 8: Task diff verified — {} files changed, {} lines added, {} lines removed",
        diff_files_changed,
        diff_lines_added,
        diff_body["linesRemoved"].as_u64().unwrap_or(0),
    );

    // =========================================================================
    // Evidence Capture
    // =========================================================================

    // Capture workspace state after task execution.
    orch.snapshot_workspace("workspace-after");

    // Dump SSE events for all discovered sessions.
    orch.dump_session_events(&session_ids, &http).await;

    // Dump workspace file listing.
    orch.dump_workspace_listing();

    // Dump executor state into executors/ subdirectory.
    let executors_dir = orch.dump_dir.join("executors");
    let _ = std::fs::create_dir_all(&executors_dir);
    if let Ok(resp) = http.get(format!("{}/executors", api_url)).send().await {
        if let Ok(body) = resp.json::<serde_json::Value>().await {
            let _ = std::fs::write(
                executors_dir.join("enrolled-executors.json"),
                serde_json::to_string_pretty(&body).unwrap_or_default(),
            );
        }
    }

    // Dump feedback request/response as JSON evidence.
    let feedback_dir = orch.dump_dir.join("feedback");
    let _ = std::fs::create_dir_all(&feedback_dir);
    let _ = std::fs::write(
        feedback_dir.join("request-1.json"),
        serde_json::to_string_pretty(&fb_body).unwrap_or_default(),
    );
    // Fetch the final state of the answered feedback as the response evidence.
    if let Ok(resp) = http
        .get(format!(
            "{}/tasks/{}/feedback/{}",
            api_url, task_id, feedback_id
        ))
        .send()
        .await
    {
        if let Ok(body) = resp.json::<serde_json::Value>().await {
            let _ = std::fs::write(
                feedback_dir.join("response-1.json"),
                serde_json::to_string_pretty(&body).unwrap_or_default(),
            );
        }
    }

    // Write comprehensive summary.
    let sessions_list =
        session_ids.iter().map(|s| format!("- `{}`", s)).collect::<Vec<_>>().join("\n");
    let summary_text = format!(
        "# Ultimate E2E Test Evidence\n\n\
         ## Results\n\n\
         | Layer | Result |\n\
         |-------|--------|\n\
         | 1. SSE Events | {sess} sessions, {events} total events, DEVELOPMENT_COMPLETE found |\n\
         | 2. Executors | 3 linux executors, fleet-check satisfied, stable post-task |\n\
         | 3. Workspace | 4 impl files via ACP, Mutagen sync to 3 followers, pytest ran |\n\
         | 4. Feedback | Create/list/respond/withdraw round-trip verified |\n\
         | 5. Milestones | 2 milestones (M0={m0} deliverables, M1={m1} deliverables) |\n\
         | 6. Channels | Slack/Telegram routing verified, timeline: {tl_in} inbound, {tl_pc} presence changes |\n\
         | 7. Semantic | Index exists ({doc_count} docs), search returns Feature-Spec.md |\n\
         | 8. Task Diff | {diff_files} files changed, {diff_added} lines added |\n\n\
         ## Sessions\n\n{sessions}\n\n\
         ## Dump Directory\n\n`{dump}`\n",
        sess = session_ids.len(),
        events = total_events,
        m0 = m0_deliverables,
        m1 = m1_deliverables,
        tl_in = timeline_result.inbound_messages.len(),
        tl_pc = timeline_result.presence_changes.len(),
        doc_count = doc_count,
        diff_files = diff_files_changed,
        diff_added = diff_lines_added,
        sessions = sessions_list,
        dump = orch.dump_dir.display(),
    );
    orch.write_summary(&summary_text);

    // =========================================================================
    // Summary
    // =========================================================================

    info!("=== Ultimate E2E Test Results ===");
    info!(
        "  Layer 1 (SSE):       {} sessions, {} events, DEVELOPMENT_COMPLETE found",
        session_ids.len(),
        total_events
    );
    info!("  Layer 2 (Executors): 3 linux executors, fleet-check validated, stable post-task");
    info!(
        "  Layer 3 (Workspace): 4 files written via ACP, greet()/farewell() verified, pytest ran for real"
    );
    info!("  Layer 4 (Feedback):  Create/list/respond/withdraw round-trip verified");
    info!(
        "  Layer 5 (Milestones): 2 milestones (M0={}, M1={} deliverables)",
        m0_deliverables, m1_deliverables
    );
    info!(
        "  Layer 6 (Channels):  Slack pre-switch ({} msgs), Telegram post-switch ({} msgs), timeline: {} inbound, {} assertions",
        slack_msgs_pre.len(),
        telegram_msgs_post.len(),
        timeline_result.inbound_messages.len(),
        timeline_result.outbound_assertions_verified,
    );
    info!(
        "  Layer 7 (Semantic):  Index exists ({} docs), search verified, log_hits={}",
        doc_count, semantic_log_hits
    );
    info!(
        "  Layer 8 (Diff):     {} files changed, {} lines added",
        diff_files_changed, diff_lines_added
    );
    info!("  Evidence:  {}", orch.dump_dir.display());
    info!("=================================");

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

    orch.cleanup().await;
}
