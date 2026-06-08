// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the M8.g executor capability inventory REST
//! endpoints.
//!
//! Covers:
//!   * GET /api/v1/executors?features=<...>(&healthy=...)
//!   * GET /api/v1/executors/{id}
//!   * GET /api/v1/executors/{id}/features
//!   * GET /api/v1/executor-features/by-name/{name}
//!   * POST /api/v1/executors/{id}/features/reannounce
//!
//! Test plumbing matches `placement_dryrun.rs`: spin a real
//! ah-rest-server bound to an ephemeral port, populate
//! `executor_features` via the same `Database` handle the server's
//! `AppState` holds, then hit the endpoints with `reqwest`.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_local_db::ExecutorFeaturesStore;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::Client;
use serial_test::serial;
use tokio::task::JoinHandle;

// =========================================================================
// helpers
// =========================================================================

async fn spawn_test_server_with_features<F, Fut>(populate: F) -> (String, JoinHandle<()>)
where
    F: FnOnce(Arc<ah_local_db::Database>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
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
    populate(Arc::clone(&state.db)).await;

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

fn descriptor_for(
    name: &str,
    version: &str,
    scope: FeatureScope,
    health: FeatureHealth,
) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: version.to_string(),
        attributes: BTreeMap::new(),
        scope,
        health,
    }
}

async fn populate_three_executors(db: Arc<ah_local_db::Database>) {
    let store = ExecutorFeaturesStore::new(db.pool());
    store
        .replace_features(
            "executor-a",
            &[descriptor_for(
                "browser.automation",
                "1.0.0",
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace_features A");
    store
        .replace_features(
            "executor-b",
            &[descriptor_for(
                "vm.kvm",
                "1.0.0",
                FeatureScope::SystemWide,
                FeatureHealth::Available,
            )],
        )
        .await
        .expect("replace_features B");
    store
        .replace_features(
            "executor-c",
            &[
                descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                ),
                descriptor_for(
                    "vm.kvm",
                    "1.0.0",
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                ),
            ],
        )
        .await
        .expect("replace_features C");
}

fn executors_field(body: &serde_json::Value) -> Vec<String> {
    body.get("executors")
        .and_then(|v| v.as_array())
        .expect("executors array present")
        .iter()
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect()
}

// =========================================================================
// M8.g verification entry: executors_list_by_feature
// =========================================================================

/// GET /api/v1/executors?features=browser.automation returns [A, C].
/// GET /api/v1/executors?features=vm.kvm returns [B, C].
/// GET /api/v1/executors?features=browser.automation,vm.kvm returns [C].
#[tokio::test]
#[serial(api_test)]
async fn executors_list_filtered_by_feature() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        populate_three_executors(db).await;
    })
    .await;

    let client = Client::new();

    // Single feature filter — browser.automation.
    let response = client
        .get(format!(
            "{}/api/v1/executors?features=browser.automation",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(ids, vec!["executor-a", "executor-c"], "body: {body}");

    // Single feature filter — vm.kvm.
    let response = client
        .get(format!("{}/api/v1/executors?features=vm.kvm", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(ids, vec!["executor-b", "executor-c"], "body: {body}");

    // Intersection (both required).
    let response = client
        .get(format!(
            "{}/api/v1/executors?features=browser.automation,vm.kvm",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(ids, vec!["executor-c"], "body: {body}");

    handle.abort();
}

/// GET /api/v1/executors?features=browser.automation&healthy=true returns
/// only the executors where browser.automation is Available.
#[tokio::test]
#[serial(api_test)]
async fn executors_list_healthy_only() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        let store = ExecutorFeaturesStore::new(db.pool());
        store
            .replace_features(
                "executor-a",
                &[descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    FeatureScope::SystemWide,
                    FeatureHealth::Available,
                )],
            )
            .await
            .unwrap();
        store
            .replace_features(
                "executor-b",
                &[descriptor_for(
                    "browser.automation",
                    "1.0.0",
                    FeatureScope::SystemWide,
                    FeatureHealth::Degraded {
                        reason: "headless mode missing".to_string(),
                    },
                )],
            )
            .await
            .unwrap();
    })
    .await;

    let client = Client::new();

    // healthy=true must drop B (Degraded).
    let response = client
        .get(format!(
            "{}/api/v1/executors?features=browser.automation&healthy=true",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(
        ids,
        vec!["executor-a"],
        "healthy=true must restrict to Available; body: {body}"
    );

    // healthy=false (or unset) keeps both.
    let response = client
        .get(format!(
            "{}/api/v1/executors?features=browser.automation",
            base_url
        ))
        .send()
        .await
        .expect("request");
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(
        ids,
        vec!["executor-a", "executor-b"],
        "healthy unset must include Degraded rows; body: {body}"
    );

    handle.abort();
}

/// GET /api/v1/executors?features= (empty value) dispatches to the
/// M8.g inventory handler and returns every executor the store knows
/// about. This is the "show me everyone with at least one advertised
/// feature" inventory view that the manager-agent tool uses.
#[tokio::test]
#[serial(api_test)]
async fn executors_list_unfiltered_returns_all_known() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        populate_three_executors(db).await;
    })
    .await;

    let client = Client::new();
    // Empty `features=` opts into the M8.g inventory shape; the
    // dispatch fires whenever the param is present, even empty.
    let response = client
        .get(format!("{}/api/v1/executors?features=", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(
        ids,
        vec!["executor-a", "executor-b", "executor-c"],
        "empty features= must list every advertising executor in lex order; body: {body}"
    );

    handle.abort();
}

// =========================================================================
// `/executors/{id}` and `/executors/{id}/features`
// =========================================================================

/// GET /api/v1/executors/{id} returns 200 with the executor's features
/// when at least one row exists, 404 otherwise.
#[tokio::test]
#[serial(api_test)]
async fn executor_detail_returns_features() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        populate_three_executors(db).await;
    })
    .await;

    let client = Client::new();
    let response = client
        .get(format!("{}/api/v1/executors/executor-a", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    assert_eq!(
        body.get("executor_id").and_then(|v| v.as_str()),
        Some("executor-a")
    );
    let features = body.get("features").and_then(|v| v.as_array()).expect("features array");
    assert_eq!(features.len(), 1, "executor-a advertises one feature");
    assert_eq!(
        features[0].get("name").and_then(|v| v.as_str()),
        Some("browser.automation")
    );

    // Unknown executor → 404.
    let response = client
        .get(format!("{}/api/v1/executors/executor-unknown", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 404);

    handle.abort();
}

/// GET /api/v1/executors/{id}/features returns 200 with an empty
/// array for an unknown executor (NOT 404 — this endpoint distinguishes
/// "exists with zero advertised" from "gone").
#[tokio::test]
#[serial(api_test)]
async fn executor_features_endpoint_returns_empty_array_for_unknown() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        populate_three_executors(db).await;
    })
    .await;

    let client = Client::new();
    let response = client
        .get(format!(
            "{}/api/v1/executors/executor-unknown/features",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let features = body.get("features").and_then(|v| v.as_array()).expect("features array");
    assert!(
        features.is_empty(),
        "unknown executor must return empty array, not 404; body: {body}"
    );

    // Known executor still returns its real features.
    let response = client
        .get(format!("{}/api/v1/executors/executor-a/features", base_url))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let features = body.get("features").and_then(|v| v.as_array()).expect("features");
    assert_eq!(features.len(), 1);

    handle.abort();
}

// =========================================================================
// `/executor-features/by-name/{name}`
// =========================================================================

/// GET /api/v1/executor-features/by-name/{name} returns the executors
/// advertising it; 404 for invalid names.
#[tokio::test]
#[serial(api_test)]
async fn executors_by_feature_returns_advertisers() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        populate_three_executors(db).await;
    })
    .await;

    let client = Client::new();
    let response = client
        .get(format!(
            "{}/api/v1/executor-features/by-name/browser.automation",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert_eq!(
        ids,
        vec!["executor-a", "executor-c"],
        "advertisers in lex order; body: {body}"
    );

    // Invalid name (no group dot) → 404.
    let response = client
        .get(format!(
            "{}/api/v1/executor-features/by-name/no_group_separator",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 404);

    // Validly-shaped name with no advertisers → 200 with empty list.
    let response = client
        .get(format!(
            "{}/api/v1/executor-features/by-name/messaging.imessage",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    let body: serde_json::Value = response.json().await.expect("json body");
    let ids = executors_field(&body);
    assert!(
        ids.is_empty(),
        "validly-shaped name with no advertisers returns empty list; body: {body}"
    );

    handle.abort();
}

// =========================================================================
// `POST /executors/{id}/features/reannounce`
// =========================================================================

/// The endpoint accepts the request and returns 202 with a documented
/// gap: dispatch requires the access-point's RPC channel, which is not
/// yet wired into the REST server.
#[tokio::test]
#[serial(api_test)]
async fn reannounce_endpoint_accepts_request() {
    let (base_url, handle) = spawn_test_server_with_features(|db| async move {
        populate_three_executors(db).await;
    })
    .await;

    let client = Client::new();
    let response = client
        .post(format!(
            "{}/api/v1/executors/executor-a/features/reannounce",
            base_url
        ))
        .send()
        .await
        .expect("request");
    assert_eq!(
        response.status().as_u16(),
        202,
        "endpoint must return 202 Accepted (dispatch is a documented gap)"
    );
    let body: serde_json::Value = response.json().await.expect("json body");
    assert_eq!(
        body.get("executor_id").and_then(|v| v.as_str()),
        Some("executor-a")
    );
    assert_eq!(
        body.get("dispatched").and_then(|v| v.as_bool()),
        Some(false),
        "dispatched=false documents the gap; body: {body}"
    );
    let note = body.get("note").and_then(|v| v.as_str()).expect("note field present");
    assert!(
        !note.is_empty(),
        "non-empty note describing the gap; body: {body}"
    );

    handle.abort();
}
