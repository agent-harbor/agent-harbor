// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for local backend routing with health checks, session
//! affinity, model discovery, and failover.
//!
//! Uses `MockBackend` — an in-process Axum server that combines:
//! - `LlmApiProxy` in scenario mode for realistic `/v1/chat/completions`
//! - Controllable `/health` state
//! - Health-aware `/v1/models`
//! - Introspection endpoints (`/introspect/request_count`, `/introspect/sessions`)

use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::RwLock;

use llm_api_proxy::backends::BackendRouter;
use llm_api_proxy::config::{BackendConfig, BackendsConfig};
use llm_api_proxy::converters::ApiFormat;
use llm_api_proxy::proxy::{ProxyMode, ProxyRequest};
use llm_api_proxy::{LlmApiProxy, ProxyConfig};

// ===========================================================================
// MockBackend: reusable test harness
// ===========================================================================

/// Shared state for a mock inference backend server.
#[derive(Clone)]
struct MockBackendState {
    /// The proxy in scenario mode — serves realistic LLM responses.
    proxy: Arc<RwLock<LlmApiProxy>>,
    /// Models this backend advertises via `/v1/models`.
    models: Vec<String>,
    /// Whether the backend is "healthy" (controls `/health` and `/v1/models`).
    healthy: Arc<AtomicBool>,
    /// How many `/v1/chat/completions` requests were received.
    request_count: Arc<AtomicUsize>,
    /// Identity string stamped into responses for routing verification.
    identity: String,
    /// Track which session IDs have hit this backend.
    seen_sessions: Arc<std::sync::Mutex<Vec<String>>>,
}

/// A controllable mock inference backend for integration tests.
struct MockBackend {
    addr: SocketAddr,
    state: MockBackendState,
}

impl MockBackend {
    /// Start a mock backend with a simple scenario that returns a canned response.
    ///
    /// The response identifies the backend via `identity` so tests can verify
    /// which backend handled a request.
    async fn start(identity: &str, models: Vec<String>) -> Self {
        let scenario_yaml = format!(
            r#"
name: mock_{identity}
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Response from {identity}"
expect:
  exitCode: 0
"#,
            identity = identity
        );

        let temp_dir = tempfile::TempDir::new().unwrap();
        let scenario_path = temp_dir.path().join("scenario.yaml");
        std::fs::File::create(&scenario_path)
            .unwrap()
            .write_all(scenario_yaml.as_bytes())
            .unwrap();

        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());

        let proxy = LlmApiProxy::new(config).await.unwrap();

        let state = MockBackendState {
            proxy: Arc::new(RwLock::new(proxy)),
            models,
            healthy: Arc::new(AtomicBool::new(true)),
            request_count: Arc::new(AtomicUsize::new(0)),
            identity: identity.to_string(),
            seen_sessions: Arc::new(std::sync::Mutex::new(Vec::new())),
        };

        let app = Router::new()
            .route("/health", get(mock_health))
            .route("/v1/models", get(mock_models))
            .route("/v1/chat/completions", post(mock_chat_completions))
            .route("/introspect/request_count", get(mock_request_count))
            .route("/introspect/sessions", get(mock_sessions))
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Keep temp_dir alive for the lifetime of the server.
        tokio::spawn(async move {
            let _keep = temp_dir;
            axum::serve(listener, app).await.unwrap();
        });

        Self { addr, state }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn set_healthy(&self, healthy: bool) {
        self.state.healthy.store(healthy, Ordering::Release);
    }

    fn request_count(&self) -> usize {
        self.state.request_count.load(Ordering::Acquire)
    }

    fn seen_sessions(&self) -> Vec<String> {
        self.state.seen_sessions.lock().unwrap().clone()
    }
}

// -- Axum handlers ----------------------------------------------------------

async fn mock_health(State(s): State<MockBackendState>) -> Response {
    if s.healthy.load(Ordering::Acquire) {
        (axum::http::StatusCode::OK, "OK").into_response()
    } else {
        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "unhealthy").into_response()
    }
}

async fn mock_models(State(s): State<MockBackendState>) -> Response {
    if !s.healthy.load(Ordering::Acquire) {
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "unhealthy").into_response();
    }

    let data: Vec<Value> = s
        .models
        .iter()
        .map(|m| {
            json!({
                "id": m,
                "object": "model",
                "created": 0,
                "owned_by": s.identity,
            })
        })
        .collect();

    Json(json!({ "object": "list", "data": data })).into_response()
}

async fn mock_chat_completions(
    State(s): State<MockBackendState>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<Value>,
) -> Response {
    s.request_count.fetch_add(1, Ordering::AcqRel);

    // Track session IDs for introspection.
    if let Some(session_id) = headers.get("x-session-id").and_then(|v| v.to_str().ok()) {
        s.seen_sessions.lock().unwrap().push(session_id.to_string());
    }

    // Use the scenario player for a realistic response.
    let proxy = s.proxy.read().await;
    let request_headers: HashMap<String, String> = headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str().ok().map(|val| (k.as_str().to_lowercase(), val.to_string()))
        })
        .collect();

    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Scenario,
        payload: body,
        headers: request_headers,
        request_id: format!("req-{}", uuid::Uuid::new_v4()),
        streaming: false,
    };

    match proxy.proxy_request(request).await {
        Ok(mut response) => {
            // Stamp backend identity into the response for routing verification.
            if let Some(obj) = response.payload.as_object_mut() {
                obj.insert(
                    "x_backend_identity".to_string(),
                    Value::String(s.identity.clone()),
                );
            }
            Json(response.payload).into_response()
        }
        Err(e) => {
            // Fallback: return a simple response with identity.
            Json(json!({
                "id": "chatcmpl-mock",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": format!("Response from {}", s.identity),
                    },
                    "finish_reason": "stop",
                }],
                "x_backend_identity": s.identity,
                "x_error": e.to_string(),
            }))
            .into_response()
        }
    }
}

async fn mock_request_count(State(s): State<MockBackendState>) -> Json<Value> {
    Json(json!({ "count": s.request_count.load(Ordering::Acquire) }))
}

async fn mock_sessions(State(s): State<MockBackendState>) -> Json<Value> {
    let sessions = s.seen_sessions.lock().unwrap().clone();
    Json(json!({ "sessions": sessions }))
}

// ===========================================================================
// Helpers
// ===========================================================================

fn make_backends_config(backends: &[&MockBackend], session_affinity: bool) -> BackendsConfig {
    BackendsConfig {
        backends: backends
            .iter()
            .map(|b| BackendConfig {
                name: b.state.identity.clone(),
                url: b.url(),
                health_endpoint: None,
            })
            .collect(),
        health_check_interval_secs: 1,
        session_affinity,
    }
}

/// Wait for the backend router to discover at least `expected` unique models.
async fn wait_for_discovery(router: &BackendRouter, expected: usize) {
    for _ in 0..50 {
        if router.all_models().await.len() >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "Timed out waiting for model discovery (expected {} models, found {})",
        expected,
        futures::executor::block_on(router.all_models()).len(),
    );
}

/// Wait until `try_route` returns `None` for a model (all backends unhealthy).
async fn wait_for_unhealthy(router: &BackendRouter, model: &str) {
    let headers = HashMap::new();
    let payload = json!({"model": model, "messages": [{"role": "user", "content": "probe"}]});
    for _ in 0..100 {
        if router.try_route(model, &headers, &payload).await.is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Timed out waiting for backends to become unhealthy");
}

/// Wait until `try_route` returns `Some` for a model (at least one backend healthy).
async fn wait_for_healthy(router: &BackendRouter, model: &str) {
    let headers = HashMap::new();
    let payload = json!({"model": model, "messages": [{"role": "user", "content": "probe"}]});
    for _ in 0..100 {
        if router.try_route(model, &headers, &payload).await.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Timed out waiting for backends to become healthy");
}

// ===========================================================================
// Tests
// ===========================================================================

/// Router discovers models from healthy backends and deduplicates.
#[tokio::test]
async fn test_model_discovery() {
    let b1 = MockBackend::start("gpu-001", vec!["llama-3".into(), "qwen-7b".into()]).await;
    let b2 = MockBackend::start("gpu-002", vec!["qwen-7b".into(), "mistral-7b".into()]).await;

    let config = make_backends_config(&[&b1, &b2], false);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 3).await;

    let model_ids: Vec<String> = router
        .all_models()
        .await
        .iter()
        .filter_map(|m| m.get("id").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .collect();

    assert!(model_ids.contains(&"llama-3".to_string()));
    assert!(model_ids.contains(&"qwen-7b".to_string()));
    assert!(model_ids.contains(&"mistral-7b".to_string()));
    assert_eq!(model_ids.len(), 3, "qwen-7b should be deduplicated");

    router.shutdown();
}

/// Requests route to the backend that serves the requested model.
#[tokio::test]
async fn test_route_to_correct_backend() {
    let b1 = MockBackend::start("backend-a", vec!["model-a".into()]).await;
    let b2 = MockBackend::start("backend-b", vec!["model-b".into()]).await;

    let config = make_backends_config(&[&b1, &b2], false);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 2).await;

    let headers = HashMap::new();
    let payload = json!({"model": "model-a", "messages": [{"role": "user", "content": "hi"}]});

    let route = router.try_route("model-a", &headers, &payload).await.unwrap();
    assert_eq!(route.backend.url, b1.url());

    let route = router.try_route("model-b", &headers, &payload).await.unwrap();
    assert_eq!(route.backend.url, b2.url());

    // Unknown model → None (fall through to cloud).
    assert!(router.try_route("unknown", &headers, &payload).await.is_none());

    router.shutdown();
}

/// Same session key always routes to the same backend.
#[tokio::test]
async fn test_session_affinity() {
    let b1 = MockBackend::start("gpu-001", vec!["shared-model".into()]).await;
    let b2 = MockBackend::start("gpu-002", vec!["shared-model".into()]).await;

    let config = make_backends_config(&[&b1, &b2], true);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 1).await;

    let mut headers = HashMap::new();
    headers.insert("x-session-id".to_string(), "session-42".to_string());
    let payload =
        json!({"model": "shared-model", "messages": [{"role": "user", "content": "hello"}]});

    let first_url = router
        .try_route("shared-model", &headers, &payload)
        .await
        .unwrap()
        .backend
        .url
        .clone();

    for _ in 0..10 {
        let url = router
            .try_route("shared-model", &headers, &payload)
            .await
            .unwrap()
            .backend
            .url
            .clone();
        assert_eq!(url, first_url, "Session affinity violated");
    }

    router.shutdown();
}

/// Unhealthy backends are excluded from routing.
#[tokio::test]
async fn test_unhealthy_backend_excluded() {
    let b1 = MockBackend::start("healthy", vec!["model-x".into()]).await;
    let b2 = MockBackend::start("sick", vec!["model-x".into()]).await;

    let config = make_backends_config(&[&b1, &b2], false);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 1).await;

    b2.set_healthy(false);
    tokio::time::sleep(Duration::from_secs(5)).await;

    let headers = HashMap::new();
    let payload = json!({"model": "model-x", "messages": [{"role": "user", "content": "test"}]});

    for _ in 0..5 {
        let url = router
            .try_route("model-x", &headers, &payload)
            .await
            .unwrap()
            .backend
            .url
            .clone();
        assert_eq!(url, b1.url(), "Request routed to unhealthy backend");
    }

    router.shutdown();
}

/// Session-pinned backend goes down → traffic fails over to the other.
#[tokio::test]
async fn test_session_affinity_failover() {
    let b1 = MockBackend::start("primary", vec!["model-f".into()]).await;
    let b2 = MockBackend::start("secondary", vec!["model-f".into()]).await;

    let config = make_backends_config(&[&b1, &b2], true);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 1).await;

    let mut headers = HashMap::new();
    headers.insert("x-session-id".to_string(), "sticky".to_string());
    let payload = json!({"model": "model-f", "messages": [{"role": "user", "content": "hi"}]});

    let pinned_url = router
        .try_route("model-f", &headers, &payload)
        .await
        .unwrap()
        .backend
        .url
        .clone();

    // Take down the pinned backend.
    if pinned_url == b1.url() {
        b1.set_healthy(false);
    } else {
        b2.set_healthy(false);
    }
    tokio::time::sleep(Duration::from_secs(5)).await;

    let new_url = router
        .try_route("model-f", &headers, &payload)
        .await
        .unwrap()
        .backend
        .url
        .clone();

    assert_ne!(new_url, pinned_url, "Should have failed over");

    router.shutdown();
}

/// All backends down → try_route returns None.
#[tokio::test]
async fn test_all_backends_down_returns_none() {
    let b1 = MockBackend::start("b1", vec!["model-z".into()]).await;
    let b2 = MockBackend::start("b2", vec!["model-z".into()]).await;

    let config = make_backends_config(&[&b1, &b2], false);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 1).await;

    b1.set_healthy(false);
    b2.set_healthy(false);
    wait_for_unhealthy(&router, "model-z").await;

    let headers = HashMap::new();
    let payload = json!({"model": "model-z", "messages": [{"role": "user", "content": "hello"}]});
    assert!(router.try_route("model-z", &headers, &payload).await.is_none());

    router.shutdown();
}

/// Backend goes down and recovers → routable again.
#[tokio::test]
async fn test_backend_recovery() {
    let b1 = MockBackend::start("recovering", vec!["model-r".into()]).await;

    let config = make_backends_config(&[&b1], false);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 1).await;

    let headers = HashMap::new();
    let payload = json!({"model": "model-r", "messages": [{"role": "user", "content": "test"}]});

    assert!(router.try_route("model-r", &headers, &payload).await.is_some());

    b1.set_healthy(false);
    wait_for_unhealthy(&router, "model-r").await;
    assert!(router.try_route("model-r", &headers, &payload).await.is_none());

    b1.set_healthy(true);
    wait_for_healthy(&router, "model-r").await;
    assert!(router.try_route("model-r", &headers, &payload).await.is_some());

    router.shutdown();
}

/// End-to-end: full LlmApiProxy with backends config forwards to mock backend
/// using scenario playback for realistic responses.
#[tokio::test]
async fn test_full_proxy_e2e_with_scenario_backend() {
    let backend = MockBackend::start("e2e-backend", vec!["test-model".into()]).await;

    let mut config = ProxyConfig::default();
    config.backends = Some(BackendsConfig {
        backends: vec![BackendConfig {
            name: "e2e-backend".to_string(),
            url: backend.url(),
            health_endpoint: None,
        }],
        health_check_interval_secs: 1,
        session_affinity: false,
    });

    let proxy = LlmApiProxy::new(config).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Live,
        payload: json!({
            "model": "test-model",
            "messages": [{"role": "user", "content": "hello from e2e test"}],
        }),
        headers: HashMap::from([("authorization".to_string(), "Bearer test-key".to_string())]),
        request_id: "e2e-test-1".to_string(),
        streaming: false,
    };

    let response = proxy.proxy_request(request).await.unwrap();
    assert_eq!(response.status, 200);

    // Verify the response came from our scenario backend.
    assert_eq!(
        response.payload["x_backend_identity"].as_str().unwrap(),
        "e2e-backend",
    );

    // Verify the mock backend tracked the request.
    assert_eq!(backend.request_count(), 1);
}

/// Multiple sessions distribute across backends (statistical).
#[tokio::test]
async fn test_session_distribution() {
    let b1 = MockBackend::start("dist-1", vec!["dist-model".into()]).await;
    let b2 = MockBackend::start("dist-2", vec!["dist-model".into()]).await;

    let config = make_backends_config(&[&b1, &b2], true);
    let router = BackendRouter::new(&config);
    wait_for_discovery(&router, 1).await;

    let payload = json!({"model": "dist-model", "messages": [{"role": "user", "content": "hi"}]});

    let mut count_1 = 0;
    let mut count_2 = 0;
    for i in 0..20 {
        let mut headers = HashMap::new();
        headers.insert("x-session-id".to_string(), format!("session-{}", i));

        let url = router
            .try_route("dist-model", &headers, &payload)
            .await
            .unwrap()
            .backend
            .url
            .clone();

        if url == b1.url() {
            count_1 += 1;
        } else {
            count_2 += 1;
        }
    }

    assert!(
        count_1 > 0 && count_2 > 0,
        "Should distribute: dist-1={}, dist-2={}",
        count_1,
        count_2,
    );

    router.shutdown();
}

/// Multi-turn conversation with session affinity: all turns hit the same
/// backend, and the backend tracks the session via introspection.
#[tokio::test]
async fn test_multi_turn_session_stickiness() {
    let b1 = MockBackend::start("turn-1", vec!["chat-model".into()]).await;
    let b2 = MockBackend::start("turn-2", vec!["chat-model".into()]).await;

    let mut config = ProxyConfig::default();
    config.backends = Some(make_backends_config(&[&b1, &b2], true));

    let proxy = LlmApiProxy::new(config).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    let session_id = "conv-abc";

    // Simulate a 5-turn conversation, each with more messages.
    let turns = vec![
        vec![json!({"role": "user", "content": "What is Rust?"})],
        vec![
            json!({"role": "user", "content": "What is Rust?"}),
            json!({"role": "assistant", "content": "A systems language."}),
            json!({"role": "user", "content": "Tell me more."}),
        ],
        vec![
            json!({"role": "user", "content": "What is Rust?"}),
            json!({"role": "assistant", "content": "A systems language."}),
            json!({"role": "user", "content": "Tell me more."}),
            json!({"role": "assistant", "content": "It has ownership."}),
            json!({"role": "user", "content": "How does borrowing work?"}),
        ],
    ];

    let mut backend_that_served: Option<String> = None;

    for messages in &turns {
        let request = ProxyRequest {
            client_format: ApiFormat::OpenAI,
            mode: ProxyMode::Live,
            payload: json!({
                "model": "chat-model",
                "messages": messages,
            }),
            headers: HashMap::from([
                ("authorization".to_string(), "Bearer key".to_string()),
                ("x-session-id".to_string(), session_id.to_string()),
            ]),
            request_id: format!("turn-{}", uuid::Uuid::new_v4()),
            streaming: false,
        };

        let response = proxy.proxy_request(request).await.unwrap();
        assert_eq!(response.status, 200);

        let identity = response.payload["x_backend_identity"].as_str().unwrap().to_string();

        match &backend_that_served {
            None => backend_that_served = Some(identity),
            Some(prev) => assert_eq!(
                *prev, identity,
                "Multi-turn conversation should stick to the same backend"
            ),
        }
    }

    // Verify via introspection that only ONE backend saw all 3 requests.
    let total = b1.request_count() + b2.request_count();
    assert_eq!(total, 3, "Exactly 3 requests should have been made");

    // One backend should have 3 requests, the other 0.
    assert!(
        b1.request_count() == 3 || b2.request_count() == 3,
        "All turns should go to the same backend: b1={}, b2={}",
        b1.request_count(),
        b2.request_count(),
    );

    // Verify the session was tracked on exactly one backend.
    let b1_sessions = b1.seen_sessions();
    let b2_sessions = b2.seen_sessions();
    let serving_sessions = if b1_sessions.is_empty() {
        &b2_sessions
    } else {
        &b1_sessions
    };
    assert_eq!(serving_sessions.len(), 3);
    assert!(serving_sessions.iter().all(|s| s == session_id));
}

/// Mid-conversation failover: backend goes down between turns, next turn
/// is served by the other backend.
#[tokio::test]
async fn test_mid_conversation_failover() {
    let b1 = MockBackend::start("conv-primary", vec!["conv-model".into()]).await;
    let b2 = MockBackend::start("conv-secondary", vec!["conv-model".into()]).await;

    let mut config = ProxyConfig::default();
    config.backends = Some(make_backends_config(&[&b1, &b2], true));

    let proxy = LlmApiProxy::new(config).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    let session_id = "failover-conv";

    // Turn 1: request succeeds.
    let request = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Live,
        payload: json!({
            "model": "conv-model",
            "messages": [{"role": "user", "content": "Turn 1"}],
        }),
        headers: HashMap::from([
            ("authorization".to_string(), "Bearer key".to_string()),
            ("x-session-id".to_string(), session_id.to_string()),
        ]),
        request_id: "turn-1".to_string(),
        streaming: false,
    };

    let resp1 = proxy.proxy_request(request).await.unwrap();
    assert_eq!(resp1.status, 200);
    let first_backend = resp1.payload["x_backend_identity"].as_str().unwrap().to_string();

    // Kill the backend that served turn 1.
    if first_backend == "conv-primary" {
        b1.set_healthy(false);
    } else {
        b2.set_healthy(false);
    }
    tokio::time::sleep(Duration::from_secs(5)).await;

    // Turn 2: should fail over to the other backend.
    let request2 = ProxyRequest {
        client_format: ApiFormat::OpenAI,
        mode: ProxyMode::Live,
        payload: json!({
            "model": "conv-model",
            "messages": [
                {"role": "user", "content": "Turn 1"},
                {"role": "assistant", "content": "Response"},
                {"role": "user", "content": "Turn 2 after failover"},
            ],
        }),
        headers: HashMap::from([
            ("authorization".to_string(), "Bearer key".to_string()),
            ("x-session-id".to_string(), session_id.to_string()),
        ]),
        request_id: "turn-2".to_string(),
        streaming: false,
    };

    let resp2 = proxy.proxy_request(request2).await.unwrap();
    assert_eq!(resp2.status, 200);
    let second_backend = resp2.payload["x_backend_identity"].as_str().unwrap().to_string();

    assert_ne!(
        first_backend, second_backend,
        "Turn 2 should be served by a different backend after failover"
    );
}
