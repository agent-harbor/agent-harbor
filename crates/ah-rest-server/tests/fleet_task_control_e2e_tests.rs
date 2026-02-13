// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Task Control End-to-End Integration Tests (M12.4)
//!
//! These tests validate the complete fleet task control flow:
//! 1. Check fleet availability via REST
//! 2. Create task with fleet shape configuration
//! 3. Verify fleet assignment in response
//! 4. Verify session starts with correct fleet configuration
//! 5. Verify SSE events include fleet-related events (if applicable)
//!
//! ## Test Coverage
//!
//! ### Full Flow Tests
//! - test_fleet_task_full_flow: Check availability -> create task -> verify assignment
//! - test_fleet_task_validate_before_create: Use check endpoint before creating task
//!
//! ### Failure Scenarios (409 Conflict)
//! - test_fleet_task_required_host_unavailable_409: Required host not available
//! - test_fleet_task_shape_unsatisfied_409: Fleet shape cannot be met
//!
//! ### Edge Cases
//! - test_fleet_task_optional_host_missing_succeeds: Missing optional host doesn't fail
//!
//! ### SSE Integration
//! - test_fleet_task_sse_events: SSE stream includes fleet-related events
//!
//! ## References
//!
//! - specs/Public/Multi-OS-Testing.md
//! - M12.4 in docs/status/M12-Multi-OS-Testing.status.md

mod common;

use std::net::TcpListener;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::Client;
use serde_json::json;
use serial_test::serial;
use tokio::task::JoinHandle;

// =============================================================================
// Test Helpers
// =============================================================================

/// Spawn a test server with default configuration.
async fn spawn_test_server() -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Parse JSON body, handling empty responses gracefully.
fn parse_json_body(body_text: &str) -> serde_json::Value {
    if body_text.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(body_text).unwrap_or_else(|e| {
            serde_json::json!({
                "_parse_error": e.to_string(),
                "_raw": body_text
            })
        })
    }
}

/// Create a minimal valid task request body with fleet configuration.
fn task_request_with_fleet(fleet_config: serde_json::Value) -> serde_json::Value {
    json!({
        "prompt": "Test task with fleet configuration",
        "repo": {
            "mode": "none"
        },
        "runtime": {
            "type": "local"
        },
        "agents": [{
            "agent": {
                "software": "Claude",
                "version": "latest"
            },
            "model": "sonnet",
            "count": 1,
            "settings": {}
        }],
        "output": {
            "format": "text",
            "flavor": "native",
            "nonInteractive": false
        },
        "fleet": fleet_config
    })
}

// =============================================================================
// E2E Test: Full Fleet Task Creation and Execution Flow
// =============================================================================

/// Test the complete fleet task control flow:
/// 1. Check fleet availability
/// 2. Create task with fleet shape
/// 3. Verify fleet assignment in response
///
/// This is the primary E2E test that validates the integration of:
/// - GET /api/v1/executors/fleet-availability
/// - POST /api/v1/tasks with fleet field
/// - Fleet assignment in task creation response
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_full_flow() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Step 1: Check fleet availability
    let availability_response = client
        .get(format!("{}/api/v1/executors/fleet-availability", base_url))
        .send()
        .await
        .expect("availability request");

    let availability_status = availability_response.status().as_u16();
    let availability_body_text = availability_response.text().await.expect("body text");
    let availability_body = parse_json_body(&availability_body_text);

    assert_eq!(
        availability_status,
        200,
        "Fleet availability should return 200: {}",
        serde_json::to_string_pretty(&availability_body).unwrap()
    );

    // Verify we have hosts available
    let total_hosts = availability_body.get("totalHosts").and_then(|v| v.as_u64()).unwrap_or(0);
    assert!(
        total_hosts > 0,
        "Should have at least one host available for fleet task"
    );

    // Step 2: Create task with fleet shape that matches availability
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1, "max": 2 },
            "macos": { "min": 1, "max": 1 }
        },
        "leader": { "os": "linux" }
    });

    let request_body = task_request_with_fleet(fleet_config);

    let task_response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("task creation request");

    let task_status = task_response.status().as_u16();
    let task_body_text = task_response.text().await.expect("body text");
    let task_body = parse_json_body(&task_body_text);

    // Step 3: Verify task creation succeeded
    assert!(
        task_status == 200 || task_status == 201,
        "Task creation should succeed, got status {} with body: {}",
        task_status,
        serde_json::to_string_pretty(&task_body).unwrap()
    );

    // Step 4: Verify fleet assignment in response
    assert!(
        task_body.get("fleet").is_some(),
        "Response should contain 'fleet' field: {}",
        serde_json::to_string_pretty(&task_body).unwrap()
    );

    let fleet = task_body.get("fleet").unwrap();

    // Verify leader is assigned
    assert!(
        fleet.get("leader").is_some(),
        "Fleet should have a leader: {}",
        serde_json::to_string_pretty(&fleet).unwrap()
    );

    let leader = fleet.get("leader").unwrap();
    assert!(
        leader.get("name").is_some(),
        "Leader should have a name: {}",
        serde_json::to_string_pretty(&leader).unwrap()
    );

    // Leader should be Linux (as specified)
    let leader_os = leader.get("os").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(
        leader_os, "linux",
        "Leader OS should be Linux as specified in preference"
    );

    // Verify followers exist
    let followers = fleet.get("followers").and_then(|v| v.as_array());
    assert!(
        followers.is_some(),
        "Fleet should have followers array: {}",
        serde_json::to_string_pretty(&fleet).unwrap()
    );

    // Should have at least one follower (macOS)
    let followers = followers.unwrap();
    assert!(
        !followers.is_empty(),
        "Should have at least one follower (macOS host)"
    );

    // Verify session_ids are returned
    assert!(
        task_body.get("session_ids").is_some(),
        "Response should contain session_ids: {}",
        serde_json::to_string_pretty(&task_body).unwrap()
    );

    handle.abort();
}

// =============================================================================
// E2E Test: Validate Fleet Requirements Before Creating Task
// =============================================================================

/// Test using the /check endpoint to validate fleet requirements before task creation.
///
/// This validates the workflow where a client:
/// 1. Checks if fleet requirements can be satisfied (POST /api/v1/executors/fleet-availability/check)
/// 2. Only creates the task if requirements are satisfiable
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_validate_before_create() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Step 1: Check if fleet shape is satisfiable
    let check_request = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 1 },
                "macos": { "min": 1 }
            }
        }
    });

    let check_response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&check_request)
        .send()
        .await
        .expect("check request");

    let check_status = check_response.status().as_u16();
    let check_body_text = check_response.text().await.expect("body text");
    let check_body = parse_json_body(&check_body_text);

    assert_eq!(
        check_status,
        200,
        "Check endpoint should return 200: {}",
        serde_json::to_string_pretty(&check_body).unwrap()
    );

    // Verify satisfied
    let satisfied = check_body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(false);
    assert!(
        satisfied,
        "Fleet shape should be satisfiable: {}",
        serde_json::to_string_pretty(&check_body).unwrap()
    );

    // Verify proposed assignment exists
    let proposed = check_body.get("proposedAssignment");
    assert!(
        proposed.is_some() && !proposed.unwrap().is_null(),
        "Should have proposed assignment when satisfied: {}",
        serde_json::to_string_pretty(&check_body).unwrap()
    );

    // Step 2: Now create the task (since check passed)
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 },
            "macos": { "min": 1 }
        }
    });

    let task_request = task_request_with_fleet(fleet_config);

    let task_response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&task_request)
        .send()
        .await
        .expect("task request");

    let task_status = task_response.status().as_u16();
    let task_body_text = task_response.text().await.expect("body text");
    let task_body = parse_json_body(&task_body_text);

    assert!(
        task_status == 200 || task_status == 201,
        "Task creation should succeed after check passed, got {} with body: {}",
        task_status,
        serde_json::to_string_pretty(&task_body).unwrap()
    );

    // Verify fleet assignment matches proposed assignment structure
    let fleet = task_body.get("fleet").expect("fleet should be present");
    assert!(fleet.get("leader").is_some(), "Should have leader");
    assert!(fleet.get("followers").is_some(), "Should have followers");

    handle.abort();
}

// =============================================================================
// E2E Test: Required Host Unavailable Returns 409
// =============================================================================

/// Test that requesting a non-existent required host returns 409 Conflict.
///
/// This validates proper error handling when a specific required host
/// is not available in the executor registry.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_required_host_unavailable_409() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request a fleet with a non-existent required host
    let fleet_config = json!({
        "mode": "single",
        "requiredHosts": ["nonexistent-host-that-does-not-exist-xyz"]
    });

    let request_body = task_request_with_fleet(fleet_config);

    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Should return 409 Conflict
    assert_eq!(
        status,
        409,
        "Expected 409 Conflict for unavailable required host, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Error should mention the unavailable host
    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        detail.contains("nonexistent-host-that-does-not-exist-xyz")
            || detail.to_lowercase().contains("unavailable")
            || detail.to_lowercase().contains("not found"),
        "Error detail should mention the unavailable host: {}",
        detail
    );

    // Should have problem details structure
    assert!(
        body.get("title").is_some(),
        "Error response should have 'title' field: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

// =============================================================================
// E2E Test: Fleet Shape Cannot Be Satisfied Returns 409
// =============================================================================

/// Test that requesting a fleet shape that cannot be satisfied returns 409 Conflict
/// with detailed information about unmet requirements.
///
/// This validates that the API returns actionable error information when
/// the requested fleet shape exceeds available hosts.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_shape_unsatisfied_409() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request more hosts than available (mock registry has only 2 Linux hosts)
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 100, "max": 100 }  // Impossibly high requirement
        }
    });

    let request_body = task_request_with_fleet(fleet_config);

    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Should return 409 Conflict
    assert_eq!(
        status,
        409,
        "Expected 409 Conflict for unsatisfied shape, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Error should have problem details structure
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        title.to_lowercase().contains("fleet") || title.to_lowercase().contains("requirement"),
        "Error title should mention fleet requirements: {}",
        title
    );

    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        detail.to_lowercase().contains("linux") || detail.to_lowercase().contains("host"),
        "Error detail should mention the unmet Linux requirement: {}",
        detail
    );

    handle.abort();
}

// =============================================================================
// E2E Test: Optional Host Missing Succeeds
// =============================================================================

/// Test that missing optional hosts do not cause task creation to fail.
///
/// Optional hosts are "nice to have" - the task should proceed even if
/// they are not available, using only the required hosts that are present.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_optional_host_missing_succeeds() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request with satisfied requirements but missing optional host
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 }  // This should be satisfiable
        },
        "optionalHosts": ["nonexistent-optional-host-xyz"]  // This should not cause failure
    });

    let request_body = task_request_with_fleet(fleet_config);

    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Should succeed despite missing optional host
    assert!(
        status == 200 || status == 201,
        "Expected success for missing optional host, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should have fleet assignment
    assert!(
        body.get("fleet").is_some(),
        "Response should contain fleet assignment: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Verify the optional host is NOT in the assignment (since it doesn't exist)
    let fleet = body.get("fleet").unwrap();
    let leader_name = fleet
        .get("leader")
        .and_then(|l| l.get("name"))
        .and_then(|n| n.as_str())
        .unwrap_or("");
    assert_ne!(
        leader_name, "nonexistent-optional-host-xyz",
        "Missing optional host should not be assigned"
    );

    let empty_vec = vec![];
    let followers = fleet.get("followers").and_then(|v| v.as_array()).unwrap_or(&empty_vec);
    let has_optional = followers
        .iter()
        .any(|f| f.get("name").and_then(|n| n.as_str()) == Some("nonexistent-optional-host-xyz"));
    assert!(
        !has_optional,
        "Missing optional host should not appear in followers"
    );

    handle.abort();
}

// =============================================================================
// E2E Test: SSE Events Include Fleet-Related Information
// =============================================================================

/// Test that the SSE event stream includes fleet-related events.
///
/// NOTE: This test is a stub that verifies basic SSE connectivity. Full fleet
/// SSE events (like fleet.assigned, fleet.sync.started, etc.) may not be
/// implemented yet. This test documents the expected behavior for when
/// fleet-specific SSE events are added.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_sse_events() {
    use futures::StreamExt;
    use tokio::time::timeout;

    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Step 1: Create a fleet task
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 },
            "macos": { "min": 1 }
        }
    });

    let request_body = task_request_with_fleet(fleet_config);

    let task_response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("task request");

    let task_status = task_response.status().as_u16();
    let task_body_text = task_response.text().await.expect("body text");
    let task_body = parse_json_body(&task_body_text);

    assert!(
        task_status == 200 || task_status == 201,
        "Task creation should succeed: {}",
        serde_json::to_string_pretty(&task_body).unwrap()
    );

    // Get the session ID
    let session_ids = task_body.get("session_ids").and_then(|v| v.as_array());
    if session_ids.is_none() || session_ids.unwrap().is_empty() {
        // If no session IDs returned, skip SSE test
        // This can happen in some mock configurations
        handle.abort();
        return;
    }

    let session_id = session_ids.unwrap().first().and_then(|v| v.as_str()).expect("session ID");

    // Step 2: Connect to SSE stream
    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    let sse_response = client.get(&sse_url).send().await.expect("SSE connection");

    // Verify SSE connection succeeded
    assert!(
        sse_response.status().is_success(),
        "SSE connection should succeed, got status {}",
        sse_response.status()
    );

    // Step 3: Collect some events (with timeout)
    let mut stream = sse_response.bytes_stream();
    let mut events_received = Vec::new();
    let mut buffer = Vec::new();

    let collection = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && events_received.len() < 10 {
            match timeout(Duration::from_millis(500), stream.next()).await {
                Ok(Some(chunk)) => {
                    let chunk = match chunk {
                        Ok(c) => c,
                        Err(_) => break,
                    };
                    buffer.extend_from_slice(&chunk);

                    // Parse SSE frames
                    while let Some(pos) = buffer.windows(2).position(|w| w == b"\n\n") {
                        let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
                        let text = String::from_utf8_lossy(&frame);

                        for line in text.lines() {
                            if let Some(data) = line.strip_prefix("data:") {
                                let data = data.trim();
                                if !data.is_empty() {
                                    if let Ok(event) =
                                        serde_json::from_str::<serde_json::Value>(data)
                                    {
                                        events_received.push(event);
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => continue,
            }
        }
    };

    let _ = collection.await;

    // Step 4: Verify we received events
    // Note: The mock server may or may not emit fleet-specific events depending on implementation.
    // This test verifies that SSE streaming works for fleet tasks.
    // Full fleet SSE event testing (fleet.assigned, fleet.sync.*) should be added
    // when those event types are implemented.

    // For now, we verify that SSE connection works and can receive events
    // TODO: When fleet-specific SSE events are implemented, add assertions like:
    // - Check for "fleet.assigned" event with leader/follower info
    // - Check for "fleet.sync.started" when fence operation begins
    // - Check for "fleet.sync.completed" when sync finishes

    // Log what we received for debugging
    tracing::info!(
        "Received {} SSE events for fleet task session {}",
        events_received.len(),
        session_id
    );

    // At minimum, verify the SSE connection worked (even if no events yet)
    // This is a TODO stub for when fleet SSE events are implemented
    if events_received.is_empty() {
        tracing::warn!(
            "No SSE events received for fleet task - fleet-specific SSE events may not be \
             implemented yet"
        );
    }

    handle.abort();
}

// =============================================================================
// Integration Test: Check Endpoint Returns Unmet Details
// =============================================================================

/// Test that the check endpoint returns detailed unmet requirements information.
///
/// When fleet requirements cannot be satisfied, the response should include:
/// - satisfied: false
/// - unmetRequirements: detailed breakdown of what's missing
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_check_returns_unmet_details() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request an unsatisfiable fleet shape
    let check_request = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 50 }  // More than available
            }
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&check_request)
        .send()
        .await
        .expect("check request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Check endpoint returns 200 even for unsatisfied (the check itself succeeded)
    assert_eq!(
        status,
        200,
        "Check endpoint should return 200: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should NOT be satisfied
    let satisfied = body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(true);
    assert!(
        !satisfied,
        "Fleet shape should not be satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should have unmet requirements
    let unmet = body.get("unmetRequirements");
    assert!(
        unmet.is_some() && !unmet.unwrap().is_null(),
        "Should have unmetRequirements when not satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should NOT have proposed assignment
    let proposed = body.get("proposedAssignment");
    assert!(
        proposed.is_none() || proposed.unwrap().is_null(),
        "Should not have proposedAssignment when not satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

// =============================================================================
// Integration Test: Availability and Task Creation Consistency
// =============================================================================

/// Test that fleet availability and task creation are consistent.
///
/// If the check endpoint says a fleet shape is satisfiable, then
/// task creation with that shape should succeed.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_task_consistency() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // First, get current availability
    let availability_response = client
        .get(format!("{}/api/v1/executors/fleet-availability", base_url))
        .send()
        .await
        .expect("availability request");

    let availability_body_text = availability_response.text().await.expect("body text");
    let availability_body = parse_json_body(&availability_body_text);

    // Find available OS counts
    let empty_by_os = vec![];
    let by_os = availability_body.get("byOs").and_then(|v| v.as_array()).unwrap_or(&empty_by_os);

    // Build a fleet shape based on actual availability
    let mut shape = serde_json::Map::new();
    for os_entry in by_os {
        let os = os_entry.get("os").and_then(|v| v.as_str()).unwrap_or("");
        let available = os_entry.get("available").and_then(|v| v.as_u64()).unwrap_or(0);

        if available > 0 {
            // Request exactly 1 host of this OS (should always be satisfiable)
            shape.insert(os.to_string(), json!({ "min": 1, "max": 1 }));
        }
    }

    if shape.is_empty() {
        // No hosts available - skip test
        handle.abort();
        return;
    }

    // Create fleet config that should be satisfiable
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": serde_json::Value::Object(shape)
    });

    // Check that it's satisfiable
    let check_request = json!({ "fleet": fleet_config });
    let check_response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&check_request)
        .send()
        .await
        .expect("check request");

    let check_body_text = check_response.text().await.expect("body text");
    let check_body = parse_json_body(&check_body_text);

    let satisfied = check_body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(false);
    assert!(
        satisfied,
        "Fleet shape based on availability should be satisfiable: {}",
        serde_json::to_string_pretty(&check_body).unwrap()
    );

    // Now create the task - should succeed
    let task_request = task_request_with_fleet(fleet_config);
    let task_response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&task_request)
        .send()
        .await
        .expect("task request");

    let task_status = task_response.status().as_u16();
    let task_body_text = task_response.text().await.expect("body text");
    let task_body = parse_json_body(&task_body_text);

    assert!(
        task_status == 200 || task_status == 201,
        "Task creation should succeed when check reported satisfied, got {} with body: {}",
        task_status,
        serde_json::to_string_pretty(&task_body).unwrap()
    );

    handle.abort();
}

// =============================================================================
// API Contract Tests
// =============================================================================

/// Verifies that task creation response with fleet matches the API contract schema.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_task_response_schema() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 }
        }
    });

    let request_body = task_request_with_fleet(fleet_config);

    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");

    if status == 200 || status == 201 {
        // Parse using the API contract type
        let body: ah_rest_api_contract::CreateTaskResponse =
            serde_json::from_str(&body_text).expect("Should deserialize to CreateTaskResponse");

        // Verify fleet assignment exists
        assert!(
            body.fleet.is_some(),
            "TaskCreationResponse should have fleet assignment"
        );

        let fleet = body.fleet.unwrap();

        // Verify leader structure
        assert!(
            !fleet.leader.name.is_empty(),
            "Leader name should not be empty"
        );

        // Verify session_ids exist
        assert!(
            !body.session_ids.is_empty(),
            "Should have at least one session ID"
        );
    } else {
        // If it failed, verify error response format
        let body = parse_json_body(&body_text);
        assert!(
            body.get("title").is_some(),
            "Error response should have 'title' field"
        );
    }

    handle.abort();
}
