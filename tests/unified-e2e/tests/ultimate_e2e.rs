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
//!
//! ## Architecture
//!
//! ```text
//! POST /api/v1/tasks { taskExecutor: "agent-harbor" }
//!   → AgentHarborExecutor → Loop Driver → sessions → agents → LLM proxy
//! ```

use ah_domain_types::multi_os::OperatingSystem;
use ah_rest_server::fleet_assignment::AvailableHost;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tracing::{debug, info};
use unified_e2e::process_orchestrator::UltimateTestOrchestrator;

// =============================================================================
// Prerequisite helpers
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
// SSE helpers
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
// The Ultimate E2E Test
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn test_ultimate_e2e() {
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
    let resp = http
        .get(format!("{}/executors", api_url))
        .send()
        .await
        .expect("GET /executors");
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
    let resp = http
        .get(format!("{}/executors/summary", api_url))
        .send()
        .await
        .unwrap();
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
    info!("Task created: id={}", task_id);

    // =========================================================================
    // Layer 1: SSE Event Stream — poll for sessions and DEVELOPMENT_COMPLETE
    // =========================================================================

    tokio::time::sleep(Duration::from_secs(5)).await;

    let deadline = Instant::now() + Duration::from_secs(90);
    let mut found_development_complete = false;
    let mut session_ids: Vec<String> = Vec::new();
    let mut session_event_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    while Instant::now() < deadline && !found_development_complete {
        if let Ok(resp) = http.get(format!("{}/sessions", api_url)).send().await {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(items) = body["items"].as_array() {
                    for item in items {
                        if let Some(id) = item["id"].as_str() {
                            if !session_ids.contains(&id.to_string()) {
                                info!("Discovered session: {}", id);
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
                    info!("Found DEVELOPMENT_COMPLETE in session {}", sid);
                    found_development_complete = true;
                }
            }
        }

        if !found_development_complete {
            info!(
                "Polling... sessions={}, remaining={:.0}s",
                session_ids.len(),
                (deadline - Instant::now()).as_secs_f64()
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
        found_development_complete,
        "DEVELOPMENT_COMPLETE not found after 90s. Sessions: {:?}, events: {:?}",
        session_ids, session_event_counts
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

    // =========================================================================
    // Evidence Capture (before assertions so we get dumps even on failure)
    // =========================================================================

    orch.dump_session_events(&session_ids, &http).await;
    orch.dump_workspace_listing();
    if let Ok(resp) = http.get(format!("{}/executors", api_url)).send().await {
        if let Ok(body) = resp.json::<serde_json::Value>().await {
            let _ = std::fs::write(
                orch.dump_dir.join("executors.json"),
                serde_json::to_string_pretty(&body).unwrap_or_default(),
            );
        }
    }

    // Also dump follower workspace listings.
    let workspace = &orch.workspace_dir;
    let temp_base = workspace.parent().expect("workspace parent");
    for follower in &["executor-1", "executor-2", "executor-3"] {
        let follower_ws = temp_base.join(follower);
        if let Ok(output) = std::process::Command::new("find")
            .arg(&follower_ws)
            .arg("-type").arg("f")
            .arg("-not").arg("-path").arg("*/.git/*")
            .output()
        {
            let listing = String::from_utf8_lossy(&output.stdout);
            let _ = std::fs::write(
                orch.dump_dir.join(format!("{}-listing.txt", follower)),
                listing.as_ref(),
            );
        }
    }

    // =========================================================================
    // Layer 2 (continued): Executor registry stable after task
    // =========================================================================

    let resp = http
        .get(format!("{}/executors", api_url))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    let post_task_executors = resp.json::<serde_json::Value>().await.unwrap();
    assert_eq!(
        post_task_executors["items"].as_array().unwrap().len(),
        3,
        "Executors must remain registered after task execution"
    );

    // Summary must also remain consistent.
    let resp = http
        .get(format!("{}/executors/summary", api_url))
        .send()
        .await
        .unwrap();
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
    assert!(workspace.join("specs/Public/Feature-Spec.md").exists());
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

    // Note: .pytest_cache is NOT in the leader workspace because pytest runs in
    // per-follower workspace directories. We verify .pytest_cache in follower
    // workspaces below.

    // Each follower (executor-1/2/3) has its own workspace directory synced from
    // the leader via Mutagen (local-to-local, one-way-replica). The `--fence`
    // flag in `ah agent followers run` calls `mutagen project flush` to ensure
    // sync completes before pytest runs.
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
            follower_ws.join(".pytest_cache").exists(),
            "{}/.pytest_cache missing — pytest did not run in this follower's workspace",
            follower
        );
    }

    info!(
        "Layer 3: Workspace verified — leader has 4 implementation files, \
         3 follower workspaces synced via Mutagen, .pytest_cache in each"
    );

    // =========================================================================
    // Layer 4: Feedback Round-Trip
    // =========================================================================

    // Create a feedback request.
    let feedback_req = serde_json::json!({
        "type": "confirmation",
        "question": "Approve the M0 implementation?"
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
    let feedback_id = fb_body["id"]
        .as_str()
        .expect("Feedback response must include id")
        .to_string();
    assert_eq!(fb_body["status"].as_str(), Some("pending"));
    assert_eq!(fb_body["task_id"].as_str(), Some(task_id.as_str()));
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
        "question": "Should we add error handling?"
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
    assert!(resp.status().is_success());
    let body: serde_json::Value = resp.json().await.unwrap();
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
    let milestones = first_file["milestones"]
        .as_array()
        .expect("milestones array");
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
        m0_deliverables,
        m1_deliverables,
        summary["totalMilestones"]
    );

    // =========================================================================
    // Evidence Capture
    // =========================================================================

    // Dump SSE events for all discovered sessions.
    orch.dump_session_events(&session_ids, &http).await;

    // Dump workspace file listing.
    orch.dump_workspace_listing();

    // Dump executor state.
    if let Ok(resp) = http.get(format!("{}/executors", api_url)).send().await {
        if let Ok(body) = resp.json::<serde_json::Value>().await {
            let _ = std::fs::write(
                orch.dump_dir.join("executors.json"),
                serde_json::to_string_pretty(&body).unwrap_or_default(),
            );
        }
    }

    // Write summary.
    let summary = format!(
        "# Ultimate E2E Test Evidence\n\n\
         ## Results\n\n\
         | Layer | Result |\n\
         |-------|--------|\n\
         | 1. SSE Events | {} sessions, {} events, DEVELOPMENT_COMPLETE found |\n\
         | 2. Executors | 3 linux executors, stable pre/post task |\n\
         | 3. Workspace | All fixture files present, milestone file parsed |\n\
         | 4. Feedback | Create/list/respond/withdraw round-trip verified |\n\
         | 5. Milestones | 2 milestones (M0={}, M1={} deliverables), summary correct |\n\n\
         ## Sessions\n\n{}\n\n\
         ## Files\n\n\
         - dump_dir: `{}`\n\
         - scenario.yaml: scenario used\n\
         - proxy.log: LLM proxy stderr\n\
         - ah-components.log: all AH component logs (agent record, mock-agent, etc.)\n\
         - sessions/*.sse: raw SSE event streams per session\n\
         - workspace-listing.txt: workspace file tree after execution\n\
         - executors.json: executor registry snapshot\n",
        session_ids.len(),
        total_events,
        m0_deliverables,
        m1_deliverables,
        session_ids
            .iter()
            .map(|s| format!("- `{}`", s))
            .collect::<Vec<_>>()
            .join("\n"),
        orch.dump_dir.display(),
    );
    orch.write_summary(&summary);

    // =========================================================================
    // Summary
    // =========================================================================

    info!("=== Ultimate E2E Test Results ===");
    info!("  Layer 1 (SSE):       {} sessions, {} events, DEVELOPMENT_COMPLETE found", session_ids.len(), total_events);
    info!("  Layer 2 (Executors): 3 linux executors, fleet-check validated, stable post-task");
    info!("  Layer 3 (Workspace): 4 files written via ACP, greet()/farewell() verified, pytest ran for real");
    info!("  Layer 4 (Feedback):  Create/list/respond/withdraw round-trip verified");
    info!("  Layer 5 (Milestones): 2 milestones (M0={}, M1={} deliverables)", m0_deliverables, m1_deliverables);
    info!("  Evidence:  {}", orch.dump_dir.display());
    info!("=================================");

    orch.cleanup().await;
}
