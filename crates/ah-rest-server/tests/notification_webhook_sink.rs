// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing Milestone A.7 (webhook sink).
//!
//! Exercises the [`WebhookSink`] end-to-end via the publish REST
//! endpoint, with the receiver implemented as a `wiremock` instance.
//! Verification entries from
//! `milestones/Notification-Routing.milestones.org` § A.7:
//!
//!   1. webhook_sink_posts_with_hmac
//!   2. webhook_sink_retries_on_5xx
//!   3. webhook_sink_response_body_resolves_await
//!
//! Tests use the per-test SQLite file pattern (NOT `:memory:`) per the
//! WhatsApp M2 aliasing-bug rule.

use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::{
    BasicNotificationRouter, ContentFormat, NewNotification, NotificationKind, NotificationPayload,
    NotificationRecipient, NotificationRouter, NotificationSource, SIGNATURE_HEADER, Urgency,
    WEBHOOK_SINK_ID, compute_signature,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_webhook_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct Booted {
    addr: String,
    state: ah_rest_server::state::AppState,
    _serve: tokio::task::JoinHandle<()>,
}

async fn boot() -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let state = deps.into_state();
    assert!(state.notification_routes.is_some(), "store must be wired");
    // Default boot wiring registers the webhook sink unconditionally.
    assert!(
        state.notification_sinks.get(WEBHOOK_SINK_ID).is_some(),
        "default boot wiring should register the webhook sink",
    );

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        state,
        _serve: serve,
    }
}

fn notif_body(kind: &str, expect_response: bool) -> Value {
    json!({
        "recipient": {"kind": "user", "id": "alice"},
        "kind": kind,
        "urgency": "Medium",
        "source": {"kind": "infrastructure", "component": "tests"},
        "payload": {
            "title": format!("hello {kind}"),
            "body": "webhook body",
            "body_format": "text",
            "attachments": [],
            "extras": {}
        },
        "expect_response": expect_response,
    })
}

async fn create_route(http: &reqwest::Client, addr: &str, body: Value) -> String {
    let url = format!("http://{addr}/api/v1/notification-routes");
    let resp = http.post(&url).json(&body).send().await.expect("post route");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST route should 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let v: Value = serde_json::from_slice(&bytes).expect("json");
    v.get("id").and_then(|s| s.as_str()).expect("id").to_string()
}

// ---------------------------------------------------------------------------
// 1. webhook_sink_posts_with_hmac
// ---------------------------------------------------------------------------
//
// Publish a notification routed to the webhook sink against a wiremock
// server.  The received request must carry the JSON-encoded Notification
// body and an `X-AH-Signature` header whose value is HMAC-SHA256(secret,
// body) hex-encoded.  We re-compute the HMAC over the captured body and
// assert it matches.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_sink_posts_with_hmac() {
    let boot = boot().await;
    let http = reqwest::Client::new();

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .and(header_exists(SIGNATURE_HEADER))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let secret = "shh-very-secret";
    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "webhook"},
        "sink_config": {
            "url": format!("{}/webhook", server.uri()),
            "secret_value": secret,
            "signature_scheme": "hmac_sha256",
            "timeout_secs": 5,
            "retry_policy": { "max_attempts": 1, "backoff": "none" }
        },
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    // Publish.
    let body = notif_body("TaskCompletion", false);
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST should 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let created: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "publish should complete on first_available webhook; got {created}",
    );

    // Capture the request the wiremock received and verify HMAC.
    let recorded = server.received_requests().await.expect("requests");
    assert_eq!(recorded.len(), 1, "exactly one webhook POST captured");
    let req: &Request = &recorded[0];
    let sig = req
        .headers
        .get(SIGNATURE_HEADER)
        .map(|v| v.to_str().expect("header utf-8").to_string())
        .or_else(|| {
            // wiremock 0.6 lowercases header names — also check the
            // canonical lowercased form to be safe.
            req.headers
                .get(&SIGNATURE_HEADER.to_ascii_lowercase()[..])
                .map(|v| v.to_str().expect("header utf-8").to_string())
        })
        .expect("X-AH-Signature header present");
    let expected = compute_signature(secret.as_bytes(), &req.body);
    assert_eq!(
        sig, expected,
        "X-AH-Signature must match HMAC-SHA256(secret, body)"
    );

    // The body must be the JSON-encoded Notification (carries `id`, `kind`, etc.).
    let body_json: Value =
        serde_json::from_slice(&req.body).expect("body should parse as JSON Notification");
    assert_eq!(
        body_json.get("kind").and_then(|v| v.as_str()),
        Some("TaskCompletion"),
    );
    assert!(
        body_json.get("id").is_some(),
        "body must include notification id"
    );
    assert_eq!(
        body_json.get("payload").and_then(|p| p.get("title")).and_then(|t| t.as_str()),
        Some("hello TaskCompletion"),
    );
}

// ---------------------------------------------------------------------------
// 2. webhook_sink_retries_on_5xx
// ---------------------------------------------------------------------------
//
// wiremock returns 503 twice then 200; the webhook sink retries with
// exponential backoff (we configure a tighter base) and succeeds on the
// third attempt.  Verify 3 requests were captured.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_sink_retries_on_5xx() {
    let boot = boot().await;
    let http = reqwest::Client::new();

    let server = MockServer::start().await;
    // The first two calls return 503; the third 200.  wiremock's
    // ordered scenarios use `up_to_n_times` to expire stub matches.
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "webhook"},
        "sink_config": {
            "url": format!("{}/webhook", server.uri()),
            "secret_value": "k",
            "timeout_secs": 5,
            // Use `none` backoff to keep the test fast; the retry
            // mechanism is what we're verifying, not the backoff
            // schedule (the backoff unit test covers that).
            "retry_policy": { "max_attempts": 3, "backoff": "none" }
        },
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    // Publish (synchronous through the rest handler — the sink retries
    // inline before returning).
    let body = notif_body("TaskCompletion", false);
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    let status = resp.status();
    let bytes = resp.bytes().await.expect("bytes");
    assert_eq!(
        status,
        reqwest::StatusCode::CREATED,
        "POST should 201; body={}",
        String::from_utf8_lossy(&bytes),
    );
    let created: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "publish should complete after retries succeed on the 3rd try; got {created}",
    );

    // 3 requests captured (2 x 503 + 1 x 200).
    let recorded = server.received_requests().await.expect("requests");
    assert_eq!(
        recorded.len(),
        3,
        "exactly 3 webhook POSTs captured (2x 503, 1x 200)",
    );
}

// ---------------------------------------------------------------------------
// 3. webhook_sink_response_body_resolves_await
// ---------------------------------------------------------------------------
//
// Publish with `expect_response=true` via the in-process
// `publish_and_await`; wiremock returns 200 with body `{"kind":
// "acknowledge"}`.  The webhook sink parses the body as a
// `ResponsePayload`, populates `DeliveryReceipt::inline_response`, and
// the router resolves the awaiter + transitions the delivery to
// `Responded`.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_sink_response_body_resolves_await() {
    let boot = boot().await;
    let http = reqwest::Client::new();

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/webhook"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"kind": "acknowledge"})))
        .expect(1)
        .mount(&server)
        .await;

    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["FeedbackRequest"]}
        },
        "sink_kind": {"kind": "webhook"},
        "sink_config": {
            "url": format!("{}/webhook", server.uri()),
            "secret_value": "k",
            "timeout_secs": 5,
            "retry_policy": { "max_attempts": 1, "backoff": "none" }
        },
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    // Build a router directly so we can call publish_and_await.  The
    // notification-routing crate exposes this surface as the in-process
    // API for sources that need synchronous responses.
    let store = boot.state.notification_routes.as_ref().expect("store").clone();
    let registry = boot.state.notification_sinks.clone();
    let awaiters = boot.state.notification_awaiters.clone();
    let resolver = boot.state.notification_resolver.as_ref().expect("resolver").clone();
    let router = BasicNotificationRouter::with_resolver_and_awaiters(
        store.clone(),
        registry,
        resolver,
        awaiters,
        DEFAULT_TENANT_ID.to_string(),
    );

    let body = NewNotification {
        recipient: NotificationRecipient::User("alice".to_string()),
        kind: NotificationKind::FeedbackRequest,
        urgency: Urgency::Medium,
        source: NotificationSource::Infrastructure {
            component: "tests".to_string(),
        },
        trust: ah_notification_routing::model::Trust::External,
        payload: NotificationPayload {
            title: "need ack".to_string(),
            body: Some("acknowledge please".to_string()),
            body_format: ContentFormat::Text,
            attachments: vec![],
            extras: serde_json::Value::Null,
        },
        expect_response: true,
        response_schema: None,
        expires_at: Some(chrono::Utc::now() + chrono::Duration::seconds(15)),
        correlation_id: None,
        idempotency_key: None,
    };

    let resolved = tokio::time::timeout(Duration::from_secs(10), router.publish_and_await(body))
        .await
        .expect("publish_and_await must not time out at the test level")
        .expect("publish_and_await");
    let id = resolved.notification.id;

    // Response payload is the typed Acknowledge variant.
    assert!(
        matches!(
            resolved.response,
            ah_notification_routing::ResponsePayload::Acknowledge
        ),
        "response payload must be Acknowledge; got {:?}",
        resolved.response,
    );
    assert_eq!(resolved.responded_via_sink, WEBHOOK_SINK_ID);
    // Parent notification is in `Completed` (record_response transitioned it).
    let resp = http
        .get(format!("http://{}/api/v1/notifications/{id}", boot.addr))
        .send()
        .await
        .expect("get");
    let v: Value = resp.json().await.expect("json");
    // The GET envelope flattens the Notification at top-level alongside
    // the `deliveries` array (see `NotificationWithDeliveries` in the
    // handlers).
    assert_eq!(
        v.get("state").and_then(|s| s.as_str()),
        Some("completed"),
        "parent must be Completed after inline response; got {v}",
    );

    // The delivery row landed in `Responded` (not just `Delivered`).
    let drows = v.get("deliveries").and_then(|d| d.as_array()).expect("deliveries array");
    assert_eq!(drows.len(), 1, "exactly one delivery; got {v}");
    assert_eq!(
        drows[0].get("state").and_then(|s| s.as_str()),
        Some("responded"),
        "delivery state must be responded; got {v}",
    );
    assert_eq!(
        drows[0].get("sink_id").and_then(|s| s.as_str()),
        Some(WEBHOOK_SINK_ID),
    );

    // wiremock observed exactly one POST.
    let recorded = server.received_requests().await.expect("requests");
    assert_eq!(recorded.len(), 1, "exactly one POST to the webhook");
}
