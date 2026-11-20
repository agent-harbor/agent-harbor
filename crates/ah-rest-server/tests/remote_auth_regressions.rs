// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Negative tests for the Remote Mode authentication boundaries. All network
//! traffic stays on ephemeral loopback listeners with synthetic credentials.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_rest_server::auth::{AuthConfig, auth_middleware};
use ah_rest_server::middleware::tenant::{
    TenantMiddlewareConfig, create_tenant_layer, tenant_middleware,
};
use ah_rest_server::tray_metrics::{LOCAL_DEVICE_NAME, MultiServerSubscriber, TokenRateAggregator};
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::{Router, middleware, routing::get};
use tower::ServiceExt;

struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The handler records access and returns a protected identifier so denial
/// checks cover both side effects and response disclosure behind real auth.
fn protected_router(auth: AuthConfig, tenant_layer: bool) -> (Router, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let handler_hits = hits.clone();
    let app = Router::new().route(
        "/api/v1/tasks",
        get(move || {
            handler_hits.fetch_add(1, Ordering::SeqCst);
            async { "protected-task-id protected-task-payload" }
        }),
    );
    let app = if tenant_layer {
        app.layer(middleware::from_fn_with_state(
            create_tenant_layer(TenantMiddlewareConfig {
                auth_config: auth,
                ..Default::default()
            }),
            tenant_middleware,
        ))
    } else {
        app.layer(middleware::from_fn(move |req, next| {
            auth_middleware(auth.clone(), req, next)
        }))
    };
    (app, hits)
}

/// Revoking the last per-user key must leave an empty allowlist, rather than
/// turn an authenticated deployment into an anonymous owner endpoint.
#[tokio::test]
async fn empty_api_key_allowlist_denies_anonymous_and_revoked_keys() {
    let mut log = TestLog::new("empty-api-key-allowlist");
    for tenant_layer in [true, false] {
        let (app, hits) = protected_router(AuthConfig::with_api_keys(HashMap::new()), tenant_layer);
        for authorization in [None, Some("ApiKey revoked-test-key")] {
            let mut request = Request::builder().uri("/api/v1/tasks").header("X-User-Id", "owner");
            if let Some(value) = authorization {
                request = request.header("Authorization", value);
            }
            let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            log.record(format!("tenant_layer={tenant_layer} authorization={authorization:?} status={status} body={body:?}"));
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert!(!String::from_utf8_lossy(&body).contains("protected-task"));
            assert_eq!(
                hits.load(Ordering::SeqCst),
                0,
                "protected handler must never run"
            );
        }
    }
}

/// Absence of an allowlist still means explicitly unconfigured authentication;
/// configuring an empty one must not disable other valid credential methods.
#[tokio::test]
async fn configured_key_and_unconfigured_auth_keep_working() {
    let mut log = TestLog::new("api-key-allowlist-controls");
    let shared_key = AuthConfig {
        api_keys: Some(HashMap::new()),
        ..AuthConfig::with_api_key("registered-key".to_string())
    };
    let per_user_key = AuthConfig::with_api_keys(HashMap::from([(
        "registered-key".to_string(),
        "registered-user".to_string(),
    )]));
    for tenant_layer in [true, false] {
        for (auth, authorization) in [
            (AuthConfig::default(), None),
            (shared_key.clone(), Some("ApiKey registered-key")),
            (per_user_key.clone(), Some("ApiKey registered-key")),
        ] {
            let (app, hits) = protected_router(auth, tenant_layer);
            let mut request = Request::builder().uri("/api/v1/tasks");
            if let Some(value) = authorization {
                request = request.header("Authorization", value);
            }
            let response = app.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            log.record(format!("tenant_layer={tenant_layer} authorization={authorization:?} status={status} body={body:?}"));
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body.as_ref(), b"protected-task-id protected-task-payload");
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
    }
}

struct MockServer {
    base_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(app: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base_url, task }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Stop the subscriber on assertion failure too: its tasks otherwise retain an
/// Arc to their owner until explicitly removed from the catalog.
struct Subscription(Arc<MultiServerSubscriber>);

impl Drop for Subscription {
    fn drop(&mut self) {
        self.0.reconcile(&BTreeMap::new());
    }
}

/// A direct authenticated SSE response must still contribute to the tray after
/// redirect following is disabled.
#[tokio::test]
async fn metrics_subscription_accepts_authenticated_stream() {
    use axum::response::Sse;
    use axum::response::sse::Event;
    use futures::StreamExt;

    let mut log = TestLog::new("metrics-direct-authenticated-stream");
    let (headers_tx, mut headers_rx) = tokio::sync::mpsc::unbounded_channel();
    let server = MockServer::start(Router::new().route(
        "/api/v1/metrics/tokens",
        get(move |headers: HeaderMap| {
            let _ = headers_tx.send(headers);
            async {
                let event = Event::default()
                    .data(r#"{"activeAgents":2,"tokensPerSec":7.0,"targetTokensPerSec":10.0}"#);
                // Keep the connection alive until the fixture is dropped, so
                // the contribution remains online for the assertion.
                Sse::new(
                    futures::stream::once(async { Ok::<_, std::convert::Infallible>(event) })
                        .chain(futures::stream::pending()),
                )
            }
        }),
    ))
    .await;
    let subscription = Subscription(Arc::new(MultiServerSubscriber::new(LOCAL_DEVICE_NAME)));
    subscription.0.reconcile(&BTreeMap::from([(
        "direct-server".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: server.base_url.clone(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("synthetic-direct-test-key".to_string()),
            api_key_file: None,
            user_id: Some("test-user".to_string()),
            enabled: true,
            ca_cert_file: None,
        },
    )]));
    let headers = tokio::time::timeout(Duration::from_secs(5), headers_rx.recv())
        .await
        .unwrap()
        .unwrap();
    log.record(format!("direct server received headers: {headers:?}"));
    assert_eq!(headers["authorization"], "ApiKey synthetic-direct-test-key");
    assert_eq!(headers["x-user-id"], "test-user");
    let local = TokenRateAggregator::new(10.0).snapshot();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let merged = subscription.0.merged(local.clone()).unwrap();
            if merged.active_agents == 2 {
                log.record(format!("authenticated SSE contribution: {merged:?}"));
                assert_eq!(merged.tokens_per_sec, 7.0);
                assert_eq!(merged.degraded, None);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("direct SSE contribution arrives");
}

/// A redirect from the configured endpoint must never send its API key or
/// attribution header to a different origin. Exercise the production subscriber
/// with two real HTTP listeners, rather than a substitute HTTP client.
#[tokio::test]
async fn metrics_subscription_does_not_forward_credentials_on_redirect() {
    let mut log = TestLog::new("metrics-redirect-credentials");
    let (leaked_tx, mut leaked_rx) = tokio::sync::mpsc::unbounded_channel();
    let destination = MockServer::start(Router::new().route(
        "/capture",
        get(move |headers: HeaderMap| {
            let _ = leaked_tx.send(headers);
            async { StatusCode::NO_CONTENT }
        }),
    ))
    .await;
    let redirect_url = format!("{}/capture", destination.base_url);
    let (source_tx, mut source_rx) = tokio::sync::mpsc::unbounded_channel();
    let source = MockServer::start(Router::new().route(
        "/api/v1/metrics/tokens",
        get(move |headers: HeaderMap| {
            let _ = source_tx.send(headers);
            let redirect_url = redirect_url.clone();
            async move { axum::response::Redirect::temporary(&redirect_url) }
        }),
    ))
    .await;
    let subscription = Subscription(Arc::new(MultiServerSubscriber::new(LOCAL_DEVICE_NAME)));
    subscription.0.reconcile(&BTreeMap::from([(
        "test-server".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: source.base_url.clone(),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("synthetic-redirect-test-key".to_string()),
            api_key_file: None,
            user_id: Some("test-user".to_string()),
            enabled: true,
            ca_cert_file: None,
        },
    )]));
    let original = tokio::time::timeout(Duration::from_secs(5), source_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        original["authorization"],
        "ApiKey synthetic-redirect-test-key"
    );
    assert_eq!(original["x-user-id"], "test-user");
    log.record("configured origin received the expected synthetic credentials");

    // A second attempt proves that the first redirect was processed and the
    // subscription returned to its configured endpoint. Bound every wait.
    tokio::select! {
        leaked = leaked_rx.recv() => {
            log.record(format!("redirect destination received headers: {leaked:?}"));
            panic!("subscription contacted the redirect destination with server credentials");
        }
        retry = tokio::time::timeout(Duration::from_secs(5), source_rx.recv()) => {
            assert!(retry.expect("subscription retries its configured origin").is_some());
        }
    }
    assert!(
        leaked_rx.try_recv().is_err(),
        "no headers or request may reach the redirect destination"
    );
    log.record("redirect rejected; retry remained on the configured origin");
}
