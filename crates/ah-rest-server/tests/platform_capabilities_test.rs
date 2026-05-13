// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the platform capabilities endpoint (M0)
//!
//! Tests that `GET /api/v1/platform/capabilities` returns the correct JSON
//! for different platform configurations.

use ah_rest_server::{Server, config::ServerConfig, dependencies::DefaultServerDependencies};
use serde_json::Value;
use serial_test::serial;
use std::{net::TcpListener, time::Duration};
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// Helper to spawn a test server with the given config
async fn spawn_test_server_with_config(config: ServerConfig) -> (String, TempDir, JoinHandle<()>) {
    let temp_dir = TempDir::new().unwrap();
    std::env::set_var("AH_HOME", temp_dir.path());

    let state = DefaultServerDependencies::new(config.clone()).await.unwrap().into_state();
    let server = Server::with_state(config.clone(), state).await.unwrap();
    let base_url = format!("http://{}", config.bind_addr);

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
async fn test_capabilities_local_mode() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let temp_dir_for_db = TempDir::new().unwrap();
    let db_path = temp_dir_for_db.path().join("test.db");
    let db_url = format!("sqlite:{}", db_path.display());

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        database_path: db_url,
        // platform.enabled defaults to false
        ..Default::default()
    };

    let (base_url, _temp_dir, _handle) = spawn_test_server_with_config(config).await;
    let client = reqwest::Client::new();

    let response = client
        .get(format!("{}/api/v1/platform/capabilities", base_url))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let json: Value = response.json().await.unwrap();

    assert_eq!(json["mode"], "local");
    assert_eq!(json["auth"], false);
    assert_eq!(json["billing"], false);
    assert_eq!(json["teams"], false);
    assert_eq!(json["managedExecutors"], false);
    assert_eq!(json["pdfExport"], false);
}
