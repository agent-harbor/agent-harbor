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

/// M0a `test_capabilities_endpoint_local`: in local mode (platform disabled)
/// the capabilities endpoint reports every platform feature as false.
///
/// Named to match the M0a verification list in
/// `platform/specs/Platform-Commercial.milestones.org`. It asserts the same
/// invariant as [`test_capabilities_local_mode`] but is the canonical,
/// milestone-named entry point exercising the REAL server stack.
#[tokio::test]
#[serial(ah_home)]
async fn test_capabilities_endpoint_local() {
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
        // platform.enabled defaults to false → local mode.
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
    // pdfExport is an infrastructure capability, not a commercial feature, and
    // is false unless a server-side PDF renderer is configured (it is not here).
    assert_eq!(json["pdfExport"], false);
}

/// M0a `test_platform_router_not_merged_local`: in local mode the conditional
/// platform router is NOT merged, so a platform-only route (`/api/v1/orgs`)
/// returns 404 — proving platform endpoints do not exist when platform mode is
/// disabled.
#[tokio::test]
#[serial(ah_home)]
async fn test_platform_router_not_merged_local() {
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
        // platform.enabled defaults to false → the platform router block in
        // server.rs is skipped.
        ..Default::default()
    };

    let (base_url, _temp_dir, _handle) = spawn_test_server_with_config(config).await;
    let client = reqwest::Client::new();

    // The platform-only `POST /api/v1/orgs` route lives exclusively inside the
    // `if config.platform.enabled { ... }` block in server.rs, so in local mode
    // it must not be routed.
    let response = client
        .post(format!("{}/api/v1/orgs", base_url))
        .json(&serde_json::json!({ "name": "Acme", "slug": "acme" }))
        .send()
        .await
        .unwrap();

    assert_eq!(
        response.status(),
        reqwest::StatusCode::NOT_FOUND,
        "platform routes must 404 when platform mode is disabled",
    );

    // The always-available capabilities endpoint is still reachable, confirming
    // the 404 above is the conditional-merge behaviour and not a dead server.
    let caps = client
        .get(format!("{}/api/v1/platform/capabilities", base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(caps.status(), reqwest::StatusCode::OK);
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

/// WS9 `test_capabilities_sharing_default_conservative`: when no
/// `sharing.default-scope` / `max-scope` is configured, the capabilities
/// endpoint surfaces the conservative OSS default (`org_members` for both), so
/// the WebUI Share menu is capped at org members exactly as it was under the
/// app-supplied `DEFAULT_POLICY`.
#[tokio::test]
#[serial(ah_home)]
async fn test_capabilities_sharing_default_conservative() {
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
        // sharing defaults to unset default/max scopes.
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

    assert_eq!(json["sharing"]["defaultScope"], "org_members");
    assert_eq!(json["sharing"]["maxScope"], "org_members");
}

/// WS9 `test_capabilities_sharing_reflects_config`: a configured
/// `sharing.max-scope = anyone_with_link` (with an explicit `default-scope =
/// signed_in`) shows through the capabilities endpoint verbatim, so the WebUI
/// Share menu's scope ceiling and pre-selection are driven by the server config.
#[tokio::test]
#[serial(ah_home)]
async fn test_capabilities_sharing_reflects_config() {
    use ah_config_types::sharing::{ShareScope, SharingConfig};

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
        sharing: SharingConfig {
            share_base_url: None,
            default_scope: Some(ShareScope::SignedIn),
            max_scope: Some(ShareScope::AnyoneWithLink),
            ..Default::default()
        },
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

    assert_eq!(json["sharing"]["defaultScope"], "signed_in");
    assert_eq!(json["sharing"]["maxScope"], "anyone_with_link");
}
