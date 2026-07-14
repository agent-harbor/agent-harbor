// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Assignment Integration Tests (M12.2)
//!
//! These tests verify the fleet assignment functionality in the REST API,
//! including task creation with fleet shape configuration, proper host
//! assignment, and error handling for unmet requirements.
//!
//! ## Test Coverage
//!
//! - test_task_creation_with_fleet_shape_returns_assignment: Verify fleet config is processed
//! - test_task_creation_fails_with_409_when_requirements_unmet: Verify proper error response
//! - test_leader_selection_explicit_host: Verify explicit host leader selection
//! - test_leader_selection_os_preference: Verify OS-based leader selection
//! - test_session_receives_fleet_configuration: Verify session knows about fleet
//!
//! ## References
//!
//! - specs/Public/Multi-OS-Testing.md
//! - M12.2 in docs/status/M12-Multi-OS-Testing.status.md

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
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("loopback bind address"),
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    // Keep the OS-assigned port reserved between allocation and serving. Binding a
    // temporary std listener and dropping it here creates a TOCTOU race with other
    // integration tests and processes allocating ephemeral ports concurrently.
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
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
// Integration Tests: Task Creation with Fleet Shape
// =============================================================================

/// Verifies that task creation with a valid fleet configuration returns
/// a fleet assignment in the response.
///
/// The mock host registry provides a standard multi-OS setup (2 Linux, 1 macOS, 1 Windows),
/// so this test should successfully assign hosts according to the fleet shape.
#[tokio::test]
#[serial(api_test)]
async fn test_task_creation_with_fleet_shape_returns_assignment() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request a fleet with 1 Linux and 1 macOS host
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1, "max": 2 },
            "macos": { "min": 1, "max": 1 }
        },
        "leader": { "os": "linux" }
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
    let body: serde_json::Value = parse_json_body(&body_text);

    // Task creation should succeed (200 or 201)
    assert!(
        status == 200 || status == 201,
        "Expected success, got status {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Response should contain fleet assignment
    assert!(
        body.get("fleet").is_some(),
        "Response should contain 'fleet' field: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    let fleet = body.get("fleet").unwrap();

    // Fleet should have a leader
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

    // Leader should be Linux (as specified in leader preference)
    let leader_os = leader.get("os").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(
        leader_os, "linux",
        "Leader OS should be Linux as specified in preference"
    );

    // Fleet should have followers
    assert!(
        fleet.get("followers").is_some(),
        "Fleet should have followers: {}",
        serde_json::to_string_pretty(&fleet).unwrap()
    );

    let followers = fleet.get("followers").unwrap().as_array().unwrap();
    assert!(
        !followers.is_empty(),
        "Should have at least one follower (macOS)"
    );

    // Check that we have the expected hosts
    let total_hosts = 1 + followers.len();
    assert!(
        total_hosts >= 2,
        "Should have at least 2 hosts (1 Linux + 1 macOS)"
    );

    handle.abort();
}

/// Verifies that task creation fails with 409 Conflict when fleet
/// requirements cannot be satisfied.
///
/// This tests the case where the requested fleet shape exceeds available hosts.
#[tokio::test]
#[serial(api_test)]
async fn test_task_creation_fails_with_409_when_requirements_unmet() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request more Linux hosts than available (mock registry has only 2 Linux)
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 10, "max": 10 }  // Too many Linux hosts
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
        "Expected 409 Conflict for unmet requirements, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Body should contain problem details with fleet requirements error
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        title.to_lowercase().contains("fleet") || title.to_lowercase().contains("requirement"),
        "Error title should mention fleet requirements: {}",
        title
    );

    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        detail.to_lowercase().contains("linux") || detail.to_lowercase().contains("host"),
        "Error detail should mention the unmet requirement: {}",
        detail
    );

    handle.abort();
}

/// Verifies that required hosts that don't exist cause a 409 error.
#[tokio::test]
#[serial(api_test)]
async fn test_task_creation_fails_with_409_for_missing_required_host() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request a specific required host that doesn't exist
    let fleet_config = json!({
        "mode": "single",
        "requiredHosts": ["nonexistent-host-xyz"]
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
        "Expected 409 Conflict for missing required host, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Error should mention the unavailable host
    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        detail.contains("nonexistent-host-xyz") || detail.to_lowercase().contains("unavailable"),
        "Error detail should mention the unavailable host: {}",
        detail
    );

    handle.abort();
}

/// Verifies that explicit host leader selection works correctly.
#[tokio::test]
#[serial(api_test)]
async fn test_leader_selection_explicit_host() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request macOS host as leader by explicit name
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 },
            "macos": { "min": 1 }
        },
        "leader": { "host": "macos-01" }  // Explicit host selection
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

    assert!(
        status == 200 || status == 201,
        "Expected success, got status {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    let fleet = body.get("fleet").expect("fleet field");
    let leader = fleet.get("leader").expect("leader field");
    let leader_name = leader.get("name").and_then(|v| v.as_str()).unwrap_or("");

    assert_eq!(
        leader_name, "macos-01",
        "Leader should be the explicitly specified host"
    );

    handle.abort();
}

/// Verifies that OS-based leader selection works when no explicit host is set.
#[tokio::test]
#[serial(api_test)]
async fn test_leader_selection_os_preference() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request macOS as leader OS preference
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 },
            "macos": { "min": 1 }
        },
        "leader": { "os": "macos" }  // OS preference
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

    assert!(
        status == 200 || status == 201,
        "Expected success, got status {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    let fleet = body.get("fleet").expect("fleet field");
    let leader = fleet.get("leader").expect("leader field");
    let leader_os = leader.get("os").and_then(|v| v.as_str()).unwrap_or("");

    assert_eq!(leader_os, "macos", "Leader OS should match the preference");

    handle.abort();
}

/// Verifies that Linux is the default leader when no preference is set.
#[tokio::test]
#[serial(api_test)]
async fn test_leader_selection_defaults_to_linux() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // No leader preference - should default to Linux
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 },
            "macos": { "min": 1 }
        }
        // No "leader" field - should default to Linux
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

    assert!(
        status == 200 || status == 201,
        "Expected success, got status {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    let fleet = body.get("fleet").expect("fleet field");
    let leader = fleet.get("leader").expect("leader field");
    let leader_os = leader.get("os").and_then(|v| v.as_str()).unwrap_or("");

    assert_eq!(
        leader_os, "linux",
        "Leader should default to Linux (best for CoW snapshots)"
    );

    handle.abort();
}

/// Verifies that task creation without fleet config works as before (backward compatibility).
#[tokio::test]
#[serial(api_test)]
async fn test_task_creation_without_fleet_works() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // No fleet configuration - should work as before
    let request_body = json!({
        "prompt": "Test task without fleet configuration",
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
        }
    });

    let response = client
        .post(format!("{}/api/v1/tasks", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status().as_u16();
    let body_text = response.text().await.expect("body text");
    let body = parse_json_body(&body_text);

    assert!(
        status == 200 || status == 201,
        "Expected success, got status {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    // Response should not contain fleet field (or it should be null)
    let fleet = body.get("fleet");
    assert!(
        fleet.is_none() || fleet.unwrap().is_null(),
        "Response should not contain fleet assignment when no fleet config provided"
    );

    // Should still have session_ids
    assert!(
        body.get("session_ids").is_some(),
        "Response should contain session_ids: {}",
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

/// Verifies that optional hosts don't cause failure when unavailable.
#[tokio::test]
#[serial(api_test)]
async fn test_optional_hosts_missing_ok() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Request with missing optional host - should succeed
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {
            "linux": { "min": 1 }
        },
        "optionalHosts": ["nonexistent-optional-host"]  // Should not cause failure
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

    // Should succeed - optional hosts don't cause failure
    assert!(
        status == 200 || status == 201,
        "Expected success for missing optional host, got status {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

/// Verifies that invalid fleet configuration returns 400 Bad Request.
#[tokio::test]
#[serial(api_test)]
async fn test_invalid_fleet_config_returns_400() {
    let (base_url, handle) = spawn_test_server().await;
    let client = Client::new();

    // Invalid: multiOs mode requires shape
    let fleet_config = json!({
        "mode": "multiOs",
        "shape": {}  // Empty shape with multiOs mode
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

    // Should return 400 Bad Request for invalid config
    assert_eq!(
        status,
        400,
        "Expected 400 Bad Request for invalid fleet config, got {} with body: {}",
        status,
        serde_json::to_string_pretty(&body).unwrap()
    );

    handle.abort();
}

// =============================================================================
// Unit Tests: Fleet Shape Parsing
// =============================================================================

#[cfg(test)]
mod unit_tests {
    use ah_domain_types::OperatingSystem;
    use ah_rest_api_contract::{FleetConfig, FleetMode, FleetShape, OsRequirement};

    /// Verifies that FleetConfig deserializes correctly from JSON.
    #[test]
    fn test_fleet_config_deserialization() {
        let json = r#"{
            "mode": "multiOs",
            "shape": {
                "linux": { "min": 2, "max": 4 },
                "macos": { "min": 1 }
            },
            "leader": { "os": "linux" },
            "requiredHosts": ["linux-dev-01"],
            "optionalHosts": ["windows-test-01"]
        }"#;

        let config: FleetConfig = serde_json::from_str(json).expect("deserialization");

        assert_eq!(config.mode, FleetMode::MultiOs);
        assert!(config.shape.get(OperatingSystem::Linux).is_some());
        assert!(config.shape.get(OperatingSystem::Macos).is_some());
        assert!(config.shape.get(OperatingSystem::Windows).is_none());

        let linux_req = config.shape.get(OperatingSystem::Linux).unwrap();
        assert_eq!(linux_req.min, 2);
        assert_eq!(linux_req.max, Some(4));

        assert_eq!(config.required_hosts, vec!["linux-dev-01"]);
        assert_eq!(config.optional_hosts, vec!["windows-test-01"]);

        let leader = config.leader.expect("leader");
        assert_eq!(leader.os, Some(OperatingSystem::Linux));
    }

    /// Verifies that FleetShape builder methods work correctly.
    #[test]
    fn test_fleet_shape_builder() {
        let shape = FleetShape::new()
            .with_linux(OsRequirement::exact(2))
            .with_macos(OsRequirement::at_least(1))
            .with_windows(OsRequirement::optional(1));

        let linux = shape.get(OperatingSystem::Linux).unwrap();
        assert_eq!(linux.min, 2);
        assert_eq!(linux.max, Some(2));

        let macos = shape.get(OperatingSystem::Macos).unwrap();
        assert_eq!(macos.min, 1);
        assert_eq!(macos.max, None);

        let windows = shape.get(OperatingSystem::Windows).unwrap();
        assert_eq!(windows.min, 0);
        assert_eq!(windows.max, Some(1));
    }

    /// Verifies that FleetConfig validation catches errors.
    #[test]
    fn test_fleet_config_validation() {
        // Empty shape with MultiOs mode should fail
        let config = FleetConfig {
            mode: FleetMode::MultiOs,
            shape: FleetShape::new(),
            ..Default::default()
        };
        assert!(config.validate_config().is_err());

        // Valid config should pass
        let valid_config =
            FleetConfig::multi_os(FleetShape::new().with_linux(OsRequirement::exact(1)));
        assert!(valid_config.validate_config().is_ok());
    }

    /// Verifies that OsRequirement bounds validation works.
    #[test]
    fn test_os_requirement_bounds() {
        // Valid: min <= max
        let valid = OsRequirement::new(1, Some(2));
        assert!(valid.validate_bounds().is_ok());

        // Invalid: min > max
        let invalid = OsRequirement::new(5, Some(2));
        assert!(invalid.validate_bounds().is_err());
    }
}
