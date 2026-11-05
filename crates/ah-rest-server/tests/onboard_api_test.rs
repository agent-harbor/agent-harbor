// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for onboarding API endpoints (M29)
//!
//! Tests the REST API endpoints used by the Electron GUI wizard, ensuring
//! they properly delegate to ah-core onboarding functions and return correct
//! JSON responses.

use ah_rest_server::{Server, config::ServerConfig, dependencies::DefaultServerDependencies};
use serde_json::Value;
use serial_test::serial;
use std::{net::TcpListener, time::Duration};
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// Helper to spawn a test server with isolated config
async fn spawn_test_server() -> (String, TempDir, JoinHandle<()>) {
    let temp_dir = TempDir::new().unwrap();
    std::env::set_var("AH_HOME", temp_dir.path());

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    // Use a unique database file per test to avoid locking issues
    let db_path = temp_dir.path().join("test.db");
    let db_url = format!("sqlite:{}", db_path.display());

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        database_path: db_url,
        ..Default::default()
    };

    let state = DefaultServerDependencies::new(config.clone()).await.unwrap().into_state();
    let server = Server::with_state(config, state).await.unwrap();
    let base_url = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    // Wait for server to be ready
    wait_for_health(&base_url).await;

    (base_url, temp_dir, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("test server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
#[serial(ah_home)]
async fn test_get_status_returns_onboarding_state() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Verify response structure
    assert!(json.get("onboarding_completed").is_some());
    assert!(json.get("platform").is_some());
    assert!(json.get("multiplexers").is_some());
    assert!(json.get("agents").is_some());

    // Verify platform is a valid string
    let platform = json["platform"].as_str().unwrap();
    assert!(
        platform == "darwin" || platform == "linux" || platform == "windows",
        "Platform should be one of: darwin, linux, windows"
    );

    // Verify multiplexers is an array
    assert!(
        json["multiplexers"].is_array(),
        "multiplexers should be an array"
    );

    // Verify agents is an array
    assert!(json["agents"].is_array(), "agents should be an array");
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_persists_configuration() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "multiplexer": "tmux",
        "agents": ["codex", "claude-code"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Verify response
    assert_eq!(json["success"], true);
    assert!(json["config_path"].is_string());

    // Verify config file was created
    let config_path = temp_dir.path().join("config.toml");
    assert!(config_path.exists(), "Config file should be created");

    // Verify config content
    let config_content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        config_content.contains("multiplexer = \"tmux\""),
        "Config should contain multiplexer"
    );
    assert!(
        config_content.contains("\"codex\""),
        "Config should contain codex"
    );
    assert!(
        config_content.contains("\"claude-code\""),
        "Config should contain claude-code"
    );
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_with_null_multiplexer() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // GUI-only users don't need a multiplexer
    let request_body = serde_json::json!({
        "multiplexer": null,
        "agents": ["codex"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();
    assert_eq!(json["success"], true);
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_rejects_empty_agents() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "multiplexer": "tmux",
        "agents": []
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    // Should return 400 Bad Request
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);

    let json: Value = response.json().await.unwrap();

    // Should be a ProblemDetails response
    assert!(json.get("title").is_some());
    assert!(json.get("detail").is_some());
}

#[tokio::test]
#[serial(ah_home)]
async fn test_import_credentials_placeholder_implementation() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "agent": "codex",
        "account_name": "default"
    });

    let response = client
        .post(format!("{}/api/onboard/import-credentials", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Placeholder returns success=false until implementation
    assert!(json["success"].is_boolean());
}

#[tokio::test]
#[serial(ah_home)]
async fn test_complete_marks_onboarding_complete() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let response = client.post(format!("{}/api/onboard/complete", base_url)).send().await.unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    assert_eq!(json["success"], true);
    assert!(json["onboarding_completed_at"].is_string());

    // Verify timestamp is valid ISO 8601
    let timestamp = json["onboarding_completed_at"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(timestamp).is_ok());
}

#[tokio::test]
#[serial(ah_home)]
async fn test_system_setup_not_implemented_on_linux() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "install_daemon": true,
        "create_cli_symlink": true
    });

    let response = client
        .post(format!("{}/api/onboard/system-setup", base_url))
        .json(&request_body)
        .send()
        .await
        .unwrap();

    if cfg!(target_os = "macos") {
        // On macOS, should return 200 with placeholder response
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    } else {
        // On Linux/other, should return 501 Not Implemented
        assert_eq!(response.status(), reqwest::StatusCode::NOT_IMPLEMENTED);
    }
}

#[tokio::test]
#[serial(ah_home)]
async fn test_full_onboarding_flow() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // Step 1: Get initial status
    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let status1: Value = response.json().await.unwrap();

    // Initially, no current_config should exist
    assert!(
        status1.get("current_config").is_none()
            || status1["current_config"].is_null()
            || (status1["current_config"].is_object()
                && status1["current_config"]["agents"].as_array().unwrap().is_empty())
    );

    // Step 2: Select tools
    let select_request = serde_json::json!({
        "multiplexer": "zellij",
        "agents": ["codex", "gemini"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&select_request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // Step 3: Get status again to verify config was saved
    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let status2: Value = response.json().await.unwrap();

    // Now current_config should reflect our selections
    assert!(status2.get("current_config").is_some());
    let current_config = &status2["current_config"];
    assert_eq!(current_config["multiplexer"], "zellij");
    assert_eq!(
        current_config["agents"].as_array().unwrap().len(),
        2,
        "Should have 2 agents"
    );

    // Step 4: Mark complete
    let response = client.post(format!("{}/api/onboard/complete", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // Verify final config file
    let config_path = temp_dir.path().join("config.toml");
    assert!(config_path.exists());
    let config_content = std::fs::read_to_string(&config_path).unwrap();
    assert!(config_content.contains("multiplexer = \"zellij\""));
    assert!(config_content.contains("\"codex\""));
    assert!(config_content.contains("\"gemini\""));
}

#[tokio::test]
#[serial(ah_home)]
async fn test_status_response_structure_matches_spec() {
    let (base_url, _temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let response = client.get(format!("{}/api/onboard/status", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    // Verify all required fields from spec
    assert!(
        json.get("onboarding_completed").is_some(),
        "Missing onboarding_completed"
    );
    assert!(json.get("platform").is_some(), "Missing platform");
    assert!(json.get("multiplexers").is_some(), "Missing multiplexers");
    assert!(json.get("agents").is_some(), "Missing agents");

    // Verify multiplexers array structure
    if let Some(multiplexers) = json["multiplexers"].as_array() {
        for mux in multiplexers {
            assert!(mux.get("name").is_some(), "Multiplexer missing name");
            assert!(mux.get("path").is_some(), "Multiplexer missing path");
            // version is optional
        }
    }

    // Verify agents array structure
    if let Some(agents) = json["agents"].as_array() {
        for agent in agents {
            assert!(agent.get("name").is_some(), "Agent missing name");
            assert!(agent.get("installed").is_some(), "Agent missing installed");
            assert!(
                agent.get("authenticated").is_some(),
                "Agent missing authenticated"
            );
            // config_path is optional
        }
    }
}

#[tokio::test]
#[serial(ah_home)]
async fn test_select_tools_updates_existing_config() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // Create initial config with some selections
    let initial_request = serde_json::json!({
        "multiplexer": "tmux",
        "agents": ["codex"]
    });

    client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&initial_request)
        .send()
        .await
        .unwrap();

    // Update with different selections
    let update_request = serde_json::json!({
        "multiplexer": "zellij",
        "agents": ["claude-code", "gemini"]
    });

    let response = client
        .post(format!("{}/api/onboard/select-tools", base_url))
        .json(&update_request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // Verify updated config
    let config_path = temp_dir.path().join("config.toml");
    let config_content = std::fs::read_to_string(&config_path).unwrap();

    // Should have new values, not old
    assert!(config_content.contains("multiplexer = \"zellij\""));
    assert!(!config_content.contains("multiplexer = \"tmux\""));
    assert!(config_content.contains("\"claude-code\""));
    assert!(config_content.contains("\"gemini\""));
    assert!(!config_content.contains("\"codex\""));
}

/// POST /api/onboard/complete records `[onboarding].completed = true` in the
/// user config, and GET /api/onboard/status reports it from there. The server
/// runs in-process against an isolated `AH_HOME`, so the file the endpoints
/// read and write is the real one on disk.
#[tokio::test]
#[serial(ah_home)]
async fn test_rest_onboard_complete_persists_completion_to_user_config() {
    let (base_url, temp_dir, _handle) = spawn_test_server().await;
    let client = reqwest::Client::new();

    let status: Value = client
        .get(format!("{}/api/onboard/status", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["onboarding_completed"], false,
        "fresh install: {status}"
    );

    let response = client.post(format!("{}/api/onboard/complete", base_url)).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let json: Value = response.json().await.unwrap();
    assert_eq!(json["success"], true);
    let completed_at = json["onboarding_completed_at"].as_str().unwrap();
    chrono::DateTime::parse_from_rfc3339(completed_at).expect("RFC 3339 timestamp");

    let config_content = std::fs::read_to_string(temp_dir.path().join("config.toml")).unwrap();
    let table: toml::Table = config_content.parse().unwrap();
    let onboarding = table["onboarding"].as_table().expect("[onboarding] table");
    assert_eq!(
        onboarding["completed"].as_bool(),
        Some(true),
        "{config_content}"
    );
    assert_eq!(onboarding["completed_at"].as_str(), Some(completed_at));
    assert!(onboarding["version"].as_str().is_some_and(|v| !v.is_empty()));

    let status: Value = client
        .get(format!("{}/api/onboard/status", base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["onboarding_completed"], true,
        "after complete: {status}"
    );
}
