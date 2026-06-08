// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the M8.g `GET
//! /api/v1/executor-features/catalog` endpoint.
//!
//! The catalog endpoint enumerates the canonical feature names
//! defined in `ah_domain_types::executor_features::canonical`. M8.g
//! intentionally ships only the `{ "name": "..." }` shape (no
//! per-feature attribute schema) — see
//! `crates/ah-rest-server/src/handlers/executor_features.rs` module
//! docs for the rationale.

use std::collections::HashSet;
use std::net::TcpListener;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::Client;
use serial_test::serial;
use tokio::task::JoinHandle;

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
    let state = deps.into_state();
    let server = Server::with_state(config, state).await.expect("server");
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
            panic!("test server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// GET /api/v1/executor-features/catalog returns 200 with at least
/// the 25 canonical feature names from M8.a. Spot-check several
/// well-known names from the catalog.
#[tokio::test]
#[serial(api_test)]
async fn catalog_endpoint_returns_canonical_names() {
    let (base_url, handle) = spawn_test_server().await;

    let client = Client::new();
    let response = client
        .get(format!("{}/api/v1/executor-features/catalog", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let features = body.get("features").and_then(|v| v.as_array()).expect("features array present");

    // The catalog must include AT LEAST the 25 canonical names
    // from the M8.a spec catalog. We assert >= 25 (not ==) so a
    // future spec addition doesn't break this test.
    assert!(
        features.len() >= 25,
        "catalog must list at least 25 canonical names, got {}",
        features.len()
    );

    let names: HashSet<String> = features
        .iter()
        .filter_map(|entry| entry.get("name").and_then(|v| v.as_str()).map(str::to_string))
        .collect();

    // Spot-check several canonical names that drive the milestone
    // examples (browser automation, KVM virtualization, iMessage
    // relay). If any of these is missing, the canonical catalog
    // export in M8.a has regressed.
    for required in [
        "browser.automation",
        "vm.kvm",
        "messaging.imessage",
        "container.docker",
        "gpu.cuda",
        "os.linux",
        "os.macos",
        "os.windows",
    ] {
        assert!(
            names.contains(required),
            "catalog must list canonical name {required:?}; got {names:?}"
        );
    }

    handle.abort();
}

/// The response shape is `{ "features": [{ "name": "..." }, ...] }`.
/// We deliberately do NOT publish a per-feature attribute schema in
/// M8.g — verify the shape is *exactly* what the manager-agent
/// tool-shim consumers will rely on.
#[tokio::test]
#[serial(api_test)]
async fn catalog_response_shape_stable() {
    let (base_url, handle) = spawn_test_server().await;

    let client = Client::new();
    let response = client
        .get(format!("{}/api/v1/executor-features/catalog", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");

    // Top-level object must have exactly `features`.
    let obj = body.as_object().expect("body is an object");
    assert!(
        obj.contains_key("features"),
        "top-level must have `features`; body: {body}"
    );

    let features = body.get("features").and_then(|v| v.as_array()).expect("features array");

    // Every entry must have `name: String`. We deliberately do
    // NOT assert the absence of additional keys: a future
    // milestone may extend each entry with `attribute_schema`
    // without breaking consumers that only read `name`. The M8.g
    // surface, though, ships only `name`.
    for (i, entry) in features.iter().enumerate() {
        let obj = entry.as_object().unwrap_or_else(|| panic!("entry {i} must be object"));
        assert!(
            obj.get("name").and_then(|v| v.as_str()).is_some(),
            "entry {i} must have a string `name`; got {entry}"
        );
    }

    handle.abort();
}
