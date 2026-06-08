// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing Milestone A.7 (SMS sink).
//!
//! Exercises the [`SmsSink`] end-to-end via the publish REST endpoint,
//! with the sink backed by a [`TestSmsProvider`] test double so the
//! tests can assert on the recorded send calls without depending on a
//! real Twilio account.  Verification entries from
//! `specs/Public/Notification-Routing.milestones.org` § A.7:
//!
//!   1. sms_sink_delivers_via_provider
//!   2. sms_sink_body_truncation
//!
//! Tests use the per-test SQLite file pattern (NOT `:memory:`) per the
//! WhatsApp M2 aliasing-bug rule.

use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::{SMS_SINK_ID, Sink, SmsProvider, SmsSink, TestSmsProvider};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_sms_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct Booted {
    addr: String,
    provider: Arc<TestSmsProvider>,
    _serve: tokio::task::JoinHandle<()>,
}

async fn boot_with_test_provider() -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let state = deps.into_state();
    assert!(state.notification_routes.is_some(), "store must be wired");

    // Replace (or add) the SMS sink with one backed by the test provider.
    let provider = Arc::new(TestSmsProvider::new("test-provider"));
    let provider_trait: Arc<dyn SmsProvider> = provider.clone();
    let sms_sink = Arc::new(SmsSink::new(provider_trait));
    state.notification_sinks.register(sms_sink as Arc<dyn Sink>);

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        provider,
        _serve: serve,
    }
}

fn notif_body_with(title: &str, body: &str) -> Value {
    json!({
        "recipient": {"kind": "user", "id": "alice"},
        "kind": "TaskCompletion",
        "urgency": "Medium",
        "source": {"kind": "infrastructure", "component": "tests"},
        "payload": {
            "title": title,
            "body": body,
            "body_format": "text",
            "attachments": [],
            "extras": {}
        },
        "expect_response": false,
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
// 1. sms_sink_delivers_via_provider
// ---------------------------------------------------------------------------
//
// Publish a notification routed to the SMS sink with the test provider.
// Verify the recipient + body + URL appendix all behave correctly.
#[tokio::test(flavor = "multi_thread")]
async fn sms_sink_delivers_via_provider() {
    let boot = boot_with_test_provider().await;
    let http = reqwest::Client::new();

    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "sms"},
        "sink_config": {
            "to_number": "+15551234567",
            "max_body_chars": 320,
            "include_response_url": true,
            "host_base_url": "https://ah.example"
        },
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    // Publish.
    let body = notif_body_with("Task done", "The build is green.");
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
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "publish should complete; got {created}",
    );

    // The delivery landed in the SMS sink, in Delivered state.
    let url = format!("http://{}/api/v1/notifications/{id}/deliveries", boot.addr);
    let resp = http.get(&url).send().await.expect("deliveries");
    let dlist: Value = resp.json().await.expect("json");
    let drows = dlist.as_array().expect("array");
    assert_eq!(drows.len(), 1, "exactly one delivery; got {dlist}");
    assert_eq!(
        drows[0].get("sink_id").and_then(|s| s.as_str()),
        Some(SMS_SINK_ID),
    );
    assert_eq!(
        drows[0].get("state").and_then(|s| s.as_str()),
        Some("delivered"),
    );
    // external_ref should round-trip the test provider's deterministic
    // message id.
    let ext = drows[0].get("external_ref").and_then(|s| s.as_str()).unwrap_or_default();
    assert!(
        ext.starts_with("test-sms-msg-"),
        "external_ref should carry the provider message id; got {ext:?}",
    );

    // The provider recorded exactly one send to the right number with
    // title + body + URL appendix.
    let calls = boot.provider.calls();
    assert_eq!(calls.len(), 1, "exactly one send recorded");
    let (to, msg) = &calls[0];
    assert_eq!(to, "+15551234567");
    assert!(
        msg.contains("Task done"),
        "body must carry the title; got {msg:?}",
    );
    assert!(
        msg.contains("The build is green."),
        "body must carry the source body; got {msg:?}",
    );
    let expected_appendix = format!("https://ah.example/api/v1/notifications/{id}");
    assert!(
        msg.contains(&expected_appendix),
        "body must carry the URL appendix; got {msg:?}",
    );
}

// ---------------------------------------------------------------------------
// 2. sms_sink_body_truncation
// ---------------------------------------------------------------------------
//
// Publish a notification with a 1000-character body via the SMS sink
// with `max_body_chars=320`.  The recorded send body must be exactly
// 320 characters and end with the URL appendix.
//
// Implementation choice: when the URL appendix would push the message
// past `max_body_chars`, the **body** is truncated harder so the URL
// fits.  The receiver values the URL (it's how they respond) more than
// the trailing characters of the body.  This matches the spec's
// "include_response_url" wording — when enabled, the URL is the
// trailing affordance that must survive truncation.
#[tokio::test(flavor = "multi_thread")]
async fn sms_sink_body_truncation() {
    let boot = boot_with_test_provider().await;
    let http = reqwest::Client::new();

    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "sms"},
        "sink_config": {
            "to_number": "+15551234567",
            "max_body_chars": 320,
            "include_response_url": true,
            "host_base_url": "https://ah.example"
        },
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    let long_body: String = "a".repeat(1000);
    let body = notif_body_with("hello", &long_body);
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id");

    let calls = boot.provider.calls();
    assert_eq!(calls.len(), 1, "exactly one send");
    let (_, msg) = &calls[0];

    let chars = msg.chars().count();
    assert_eq!(
        chars, 320,
        "body must be truncated to exactly 320 chars; got {chars} chars: {msg:?}",
    );

    // The URL appendix is the trailing affordance and must survive
    // truncation in full.
    let expected_appendix = format!("\nhttps://ah.example/api/v1/notifications/{id}");
    assert!(
        msg.ends_with(&expected_appendix),
        "body must end with the URL appendix; got {msg:?}",
    );

    // The truncated content portion should carry an ellipsis marker
    // right before the appendix, confirming we hit the truncation
    // branch (rather than the "body fits exactly" branch).
    assert!(
        msg.contains("…\nhttps://ah.example/"),
        "ellipsis marker should precede the URL appendix on truncation; got {msg:?}",
    );
}
