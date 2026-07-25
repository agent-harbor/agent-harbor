// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Availability Integration Tests (M12.3)
//!
//! These tests verify the fleet availability endpoints in the REST API,
//! including availability queries by OS, status filtering, and fleet
//! shape satisfaction checking.
//!
//! ## Test Coverage
//!
//! ### GET /api/v1/executors/fleet-availability
//! - test_fleet_availability_returns_hosts_by_os: Verify per-OS grouping
//! - test_fleet_availability_os_filter: Verify OS filter parameter
//! - test_fleet_availability_status_filter: Verify status filter parameter
//!
//! ### POST /api/v1/executors/fleet-availability/check
//! - test_fleet_availability_check_satisfied: Verify satisfied fleet shapes
//! - test_fleet_availability_check_not_satisfied: Verify unmet requirements
//! - test_fleet_availability_check_proposed_assignment: Verify proposed assignment
//! - test_fleet_availability_check_invalid_config: Verify error handling
//!
//! ## References
//!
//! - specs/Public/Multi-OS-Testing.md
//! - M12.3 in docs/status/M12-Multi-OS-Testing.status.md

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_rest_server::{
    BoundServer, DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::Client;
use serde_json::json;
use serial_test::serial;
use tokio::{net::TcpListener, task::JoinHandle};

// =============================================================================
// Test Helpers
// =============================================================================

/// Spawn a test server with default configuration.
async fn spawn_test_server() -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind to ephemeral port");
    let (bind, server) = bind_test_server(listener).await;

    let handle = tokio::spawn(async move {
        server.serve().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

/// Construct a server around an already-bound listener.
///
/// Keeping the listener owned across dependency construction closes the
/// bind-to-port-0 TOCTOU window where an unrelated test process could claim the
/// selected port before `Server::run()` rebound it.
async fn bind_test_server(listener: TcpListener) -> (String, BoundServer) {
    let addr = listener.local_addr().expect("port");

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("attach pre-bound listener");
    let bind = format!("http://{}", addr);

    (bind, server)
}

fn write_fixture_log(test_name: &str, contents: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after epoch")
        .as_nanos();
    let dir = PathBuf::from("target/test-logs/fleet-availability");
    std::fs::create_dir_all(&dir).expect("create fleet availability log directory");
    let path = dir.join(format!(
        "{test_name}-{}-{timestamp}.log",
        std::process::id()
    ));
    std::fs::write(&path, contents).expect("write fleet availability test log");
    path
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

// =============================================================================
// Integration Tests: GET /api/v1/executors/fleet-availability
// =============================================================================

#[tokio::test]
#[serial(api_test)]
async fn test_server_fixture_retains_prebound_port_before_serve() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fixture listener");
    let addr = listener.local_addr().expect("fixture listener address");
    let (base_url, server) = bind_test_server(listener).await;

    let competing_bind = TcpListener::bind(addr).await;
    let log = write_fixture_log(
        "test_server_fixture_retains_prebound_port_before_serve",
        &format!(
            "reserved_addr={addr}\nbase_url={base_url}\ncompeting_bind={:?}\n",
            competing_bind.as_ref().map(|listener| listener.local_addr())
        ),
    );
    assert!(
        competing_bind.is_err(),
        "the fleet fixture exposed {addr} between allocation and serve; log={} size={} bytes",
        log.display(),
        std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
    );

    let handle = tokio::spawn(async move {
        server.serve().await.expect("server run");
    });
    wait_for_health(&base_url).await;
    handle.abort();
}

/// Verifies that fleet availability returns hosts grouped by OS.
///
/// The mock host registry provides a standard multi-OS setup (2 Linux, 1 macOS, 1 Windows),
/// so we should see availability for all three operating systems.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_returns_hosts_by_os() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    let response = client
        .get(format!("{}/api/v1/executors/fleet-availability", base_url))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Should return 200 OK
    assert_eq!(
        status,
        200,
        "Expected 200 OK, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should have total hosts
    assert!(
        body.get("totalHosts").is_some(),
        "Response should contain 'totalHosts': {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    let total_hosts = body.get("totalHosts").and_then(|v| v.as_u64()).unwrap_or(0);
    assert!(total_hosts > 0, "Should have at least one host");

    // Should have available hosts
    assert!(
        body.get("availableHosts").is_some(),
        "Response should contain 'availableHosts': {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should have byOs array
    assert!(
        body.get("byOs").is_some(),
        "Response should contain 'byOs': {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    let by_os = body.get("byOs").unwrap().as_array().expect("byOs should be array");
    assert!(!by_os.is_empty(), "byOs should not be empty");

    // Each entry should have os, total, available, and hosts
    for entry in by_os {
        assert!(
            entry.get("os").is_some(),
            "OS entry should have 'os' field: {}",
            serde_json::to_string_pretty(entry).unwrap()
        );
        assert!(
            entry.get("total").is_some(),
            "OS entry should have 'total' field: {}",
            serde_json::to_string_pretty(entry).unwrap()
        );
        assert!(
            entry.get("available").is_some(),
            "OS entry should have 'available' field: {}",
            serde_json::to_string_pretty(entry).unwrap()
        );
    }

    handle.abort();
}

/// Verifies that OS filter works correctly for fleet availability.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_os_filter() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Filter for Linux only
    let response = client
        .get(format!(
            "{}/api/v1/executors/fleet-availability?os=linux",
            base_url
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert_eq!(
        status,
        200,
        "Expected 200 OK, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    let by_os = body.get("byOs").unwrap().as_array().expect("byOs should be array");

    // Should only have Linux entries
    for entry in by_os {
        let os = entry.get("os").and_then(|v| v.as_str()).unwrap_or("");
        assert_eq!(
            os,
            "linux",
            "With OS filter, should only return Linux: {}",
            serde_json::to_string_pretty(entry).unwrap()
        );
    }

    handle.abort();
}

/// Verifies that case-insensitive OS filter works (e.g., "Linux", "LINUX", "darwin").
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_os_filter_case_insensitive() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Try various case combinations
    for os_filter in ["linux", "LINUX", "Linux"] {
        let response = client
            .get(format!(
                "{}/api/v1/executors/fleet-availability?os={}",
                base_url, os_filter
            ))
            .send()
            .await
            .expect("request");

        let status = response.status().as_u16();
        assert_eq!(status, 200, "OS filter '{}' should work", os_filter);

        let body_text = response.text().await.expect("body text");
        let body = parse_json_body(&body_text);
        let total = body.get("totalHosts").and_then(|v| v.as_u64()).unwrap_or(0);
        assert!(total > 0, "OS filter '{}' should return hosts", os_filter);
    }

    // Try darwin alias for macOS
    let response = client
        .get(format!(
            "{}/api/v1/executors/fleet-availability?os=darwin",
            base_url
        ))
        .send()
        .await
        .expect("request");

    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);
    let by_os = body.get("byOs").unwrap().as_array().expect("byOs should be array");

    // Should only have macOS entries
    for entry in by_os {
        let os = entry.get("os").and_then(|v| v.as_str()).unwrap_or("");
        assert_eq!(
            os,
            "macos",
            "'darwin' filter should return macOS: {}",
            serde_json::to_string_pretty(entry).unwrap()
        );
    }

    handle.abort();
}

/// Verifies that status filter works for fleet availability.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_status_filter() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Filter for available hosts only
    let response = client
        .get(format!(
            "{}/api/v1/executors/fleet-availability?status=available",
            base_url
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert_eq!(
        status,
        200,
        "Expected 200 OK, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // For each OS, available should equal total (since MockHostRegistry has all available)
    let by_os = body.get("byOs").unwrap().as_array().expect("byOs should be array");
    for entry in by_os {
        let total = entry.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
        let available = entry.get("available").and_then(|v| v.as_u64()).unwrap_or(0);
        assert_eq!(
            total,
            available,
            "With status=available filter, total should equal available: {}",
            serde_json::to_string_pretty(entry).unwrap()
        );
    }

    handle.abort();
}

/// Verifies that combined filters work correctly.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_combined_filters() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Filter for available Linux hosts only
    let response = client
        .get(format!(
            "{}/api/v1/executors/fleet-availability?os=linux&status=available",
            base_url
        ))
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert_eq!(
        status,
        200,
        "Expected 200 OK, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    let by_os = body.get("byOs").unwrap().as_array().expect("byOs should be array");

    // Should only have Linux entries
    for entry in by_os {
        let os = entry.get("os").and_then(|v| v.as_str()).unwrap_or("");
        assert_eq!(os, "linux", "Combined filter should only return Linux");
    }

    // Should have at least one Linux host
    let total = body.get("totalHosts").and_then(|v| v.as_u64()).unwrap_or(0);
    assert!(total > 0, "Should have at least one available Linux host");

    handle.abort();
}

// =============================================================================
// Integration Tests: POST /api/v1/executors/fleet-availability/check
// =============================================================================

/// Verifies that a satisfiable fleet shape returns satisfied=true.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_check_satisfied() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request a fleet shape that should be satisfiable
    let request_body = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 1, "max": 2 },
                "macos": { "min": 1, "max": 1 }
            }
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert_eq!(
        status,
        200,
        "Expected 200 OK, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should be satisfied
    let satisfied = body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(false);
    assert!(
        satisfied,
        "Fleet shape should be satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should have proposed assignment
    assert!(
        body.get("proposedAssignment").is_some()
            && !body.get("proposedAssignment").unwrap().is_null(),
        "Should have proposed assignment when satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should not have unmet requirements
    let unmet = body.get("unmetRequirements");
    assert!(
        unmet.is_none() || unmet.unwrap().is_null(),
        "Should not have unmet requirements when satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

/// Verifies that an unsatisfiable fleet shape returns satisfied=false.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_check_not_satisfied() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request more hosts than available
    let request_body = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 10, "max": 10 }  // Need 10 Linux, only have 2
            }
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Should return 200 OK (the check itself succeeded, just not satisfied)
    assert_eq!(
        status,
        200,
        "Expected 200 OK even for unsatisfied check, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should not be satisfied
    let satisfied = body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(true);
    assert!(
        !satisfied,
        "Fleet shape should not be satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should not have proposed assignment
    let assignment = body.get("proposedAssignment");
    assert!(
        assignment.is_none() || assignment.unwrap().is_null(),
        "Should not have proposed assignment when not satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Should have unmet requirements
    assert!(
        body.get("unmetRequirements").is_some()
            && !body.get("unmetRequirements").unwrap().is_null(),
        "Should have unmet requirements when not satisfied: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

/// Verifies that proposed assignment contains correct leader and followers.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_check_proposed_assignment() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    let request_body = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 1 },
                "macos": { "min": 1 }
            },
            "leader": { "os": "macos" }  // Prefer macOS as leader
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert_eq!(status, 200);

    let satisfied = body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(false);
    assert!(satisfied, "Should be satisfied");

    let assignment = body.get("proposedAssignment").expect("proposedAssignment");

    // Check leader
    let leader = assignment.get("leader").expect("leader");
    let leader_os = leader.get("os").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(
        leader_os,
        "macos",
        "Leader should be macOS as specified: {}",
        serde_json::to_string_pretty(leader).unwrap()
    );

    // Leader should have name and assignment type
    assert!(
        leader.get("name").is_some(),
        "Leader should have name: {}",
        serde_json::to_string_pretty(leader).unwrap()
    );
    assert!(
        leader.get("assignment").is_some(),
        "Leader should have assignment type: {}",
        serde_json::to_string_pretty(leader).unwrap()
    );

    // Check followers
    let followers = assignment.get("followers").and_then(|v| v.as_array());
    assert!(
        followers.is_some(),
        "Assignment should have followers array: {}",
        serde_json::to_string_pretty(assignment).unwrap()
    );

    let followers = followers.unwrap();
    assert!(
        !followers.is_empty(),
        "Should have at least one follower (Linux)"
    );

    // At least one follower should be Linux
    let has_linux_follower =
        followers.iter().any(|f| f.get("os").and_then(|v| v.as_str()) == Some("linux"));
    assert!(has_linux_follower, "Should have a Linux follower");

    handle.abort();
}

/// Verifies that invalid fleet configuration returns 400 Bad Request.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_check_invalid_config() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Invalid: multiOs mode requires non-empty shape
    let request_body = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {}  // Empty shape with multiOs mode
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    // Should return 400 Bad Request
    assert_eq!(
        status,
        400,
        "Expected 400 Bad Request for invalid config, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

/// Verifies that missing required hosts returns satisfied=false.
#[tokio::test]
#[serial(api_test)]
async fn test_fleet_availability_check_missing_required_host() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    let request_body = json!({
        "fleet": {
            "mode": "single",
            "requiredHosts": ["nonexistent-host-xyz"]
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert_eq!(status, 200);

    let satisfied = body.get("satisfied").and_then(|v| v.as_bool()).unwrap_or(true);
    assert!(
        !satisfied,
        "Should not be satisfied with missing required host"
    );

    // Unmet requirements should mention the unavailable host
    let unmet = body.get("unmetRequirements").expect("unmetRequirements");
    let unavailable_hosts = unmet.get("unavailableHosts").and_then(|v| v.as_array());
    assert!(
        unavailable_hosts.is_some(),
        "Should list unavailable hosts: {}",
        serde_json::to_string_pretty(unmet).unwrap()
    );

    let unavailable = unavailable_hosts.unwrap();
    let has_missing = unavailable.iter().any(|h| h.as_str() == Some("nonexistent-host-xyz"));
    assert!(
        has_missing,
        "Should mention the missing required host: {}",
        serde_json::to_string_pretty(unavailable).unwrap()
    );

    handle.abort();
}

// =============================================================================
// API Contract Tests
// =============================================================================

/// Verifies that availability response schema matches specification.
#[tokio::test]
#[serial(api_test)]
async fn test_availability_response_schema() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    let response = client
        .get(format!("{}/api/v1/executors/fleet-availability", base_url))
        .send()
        .await
        .expect("request");

    let body_text = response.text().await.expect("body text");
    let body: ah_rest_api_contract::FleetAvailabilityResponse =
        serde_json::from_str(&body_text).expect("Should deserialize to FleetAvailabilityResponse");

    // Verify structure
    assert!(body.total_hosts >= body.available_hosts);

    // Verify OS availability entries
    for os_avail in &body.by_os {
        assert!(os_avail.total >= os_avail.available);
        assert_eq!(os_avail.available as usize, os_avail.hosts.len());
    }

    handle.abort();
}

/// Verifies that check response schema matches specification.
#[tokio::test]
#[serial(api_test)]
async fn test_check_response_schema() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    let request_body = json!({
        "fleet": {
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 1 }
            }
        }
    });

    let response = client
        .post(format!(
            "{}/api/v1/executors/fleet-availability/check",
            base_url
        ))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let body_text = response.text().await.expect("body text");
    let body: ah_rest_api_contract::FleetAvailabilityCheckResponse =
        serde_json::from_str(&body_text)
            .expect("Should deserialize to FleetAvailabilityCheckResponse");

    // For satisfied=true, should have proposed_assignment
    assert!(body.satisfied);
    assert!(body.proposed_assignment.is_some());
    assert!(body.unmet_requirements.is_none());

    let assignment = body.proposed_assignment.unwrap();
    assert!(!assignment.leader.name.is_empty());

    handle.abort();
}
