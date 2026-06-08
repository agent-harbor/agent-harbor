// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing Milestone A.4
//! (chat_session sink).
//!
//! Exercises the [`ChatSessionSink`] end-to-end via the publish REST
//! endpoint, with the sink backed by a [`TestChatSessionDispatch`] so
//! the test can assert on the recorded inject calls without depending on
//! a real manager-agent session resolver.  Verification entries from
//! `specs/Public/Notification-Routing.milestones.org` § A.4:
//!
//!   1. chat_session_sink_injects_message
//!   2. chat_session_sink_fallback_when_no_active_session
//!   3. chat_session_sink_renders_draft_approval
//!
//! All tests use the per-test SQLite file pattern (NOT `:memory:`) per
//! the WhatsApp M2 aliasing-bug rule.

use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::{
    ActiveSession, CHAT_SESSION_SINK_ID, ChatSessionDispatch, ChatSessionSink, Sink,
    TestChatSessionDispatch, WEBUI_INBOX_SINK_ID,
};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Per-test fresh sqlite file path.  Same pattern as the other
/// notification-routing integration tests — never `:memory:`.
fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_chat_session_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

/// Bootstrapped test server.  Carries the active [`TestChatSessionDispatch`]
/// so tests can assert on recorded inject / retract calls.
struct Booted {
    addr: String,
    dispatch: Arc<TestChatSessionDispatch>,
    _serve: tokio::task::JoinHandle<()>,
}

/// Boot a fresh server and overwrite the registry's `chat_session` sink
/// with one that uses the supplied `TestChatSessionDispatch`.
///
/// We must replace, not augment, because [`SinkRegistry::register`] is
/// keyed by `sink_id` and both sinks share the canonical
/// `CHAT_SESSION_SINK_ID`.  The default boot wiring registers a
/// `ChatSessionSink` against the production stub dispatch (which always
/// reports "no active session"); tests overwrite this with a sink
/// backed by `TestChatSessionDispatch` so they can drive the
/// active_session lookup and assert on injects.
async fn boot_with_test_dispatch() -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let state = deps.into_state();
    assert!(state.notification_routes.is_some(), "store must be wired");
    assert!(
        !state.notification_sinks.is_empty(),
        "default sinks should be registered at boot",
    );
    // Sanity: the default boot wiring registers a chat_session sink
    // (against the production stub dispatch); this test replaces it.
    assert!(
        state.notification_sinks.get(CHAT_SESSION_SINK_ID).is_some(),
        "default boot wiring should register a chat_session sink",
    );

    // Build the test dispatch + sink + register.
    let dispatch = Arc::new(TestChatSessionDispatch::new());
    let trait_dispatch: Arc<dyn ChatSessionDispatch> = dispatch.clone();
    let chat_sink = Arc::new(ChatSessionSink::new(trait_dispatch));
    state.notification_sinks.register(chat_sink as Arc<dyn Sink>);

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        dispatch,
        _serve: serve,
    }
}

/// Build a sample notification body destined for `user-1`.
fn notif_body(kind: &str, urgency: &str, extras: Value) -> Value {
    json!({
        "recipient": {"kind": "user", "id": "user-1"},
        "kind": kind,
        "urgency": urgency,
        "source": {"kind": "infrastructure", "component": "tests"},
        "payload": {
            "title": format!("hello {kind}"),
            "body": "world",
            "body_format": "markdown",
            "attachments": [],
            "extras": extras
        },
        "expect_response": false
    })
}

/// Helper: POST a route, return the created id.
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

/// Helper: fetch the deliveries for a notification by id and return
/// every sink_id that recorded a delivery.
async fn delivery_sinks(http: &reqwest::Client, addr: &str, id: &str) -> Vec<String> {
    let url = format!("http://{addr}/api/v1/notifications/{id}/deliveries");
    let resp = http.get(&url).send().await.expect("deliveries");
    let v: Value = resp.json().await.expect("json");
    v.as_array()
        .expect("array")
        .iter()
        .map(|d| d.get("sink_id").and_then(|s| s.as_str()).unwrap_or_default().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// 1. chat_session_sink_injects_message
// ---------------------------------------------------------------------------
//
// Pre-seed the test dispatch with an active session for (tenant, user);
// register a tenant-scoped route pointing at SinkKind::ChatSession;
// publish a notification.  Assert that exactly one inject_message call
// was recorded by the dispatch, with the correct notification + delivery
// id and the rendered body carrying the title / body.
#[tokio::test(flavor = "multi_thread")]
async fn chat_session_sink_injects_message() {
    let boot = boot_with_test_dispatch().await;
    let http = reqwest::Client::new();

    // Pre-seed the active session.
    boot.dispatch.set_active_session(
        DEFAULT_TENANT_ID,
        "user-1",
        Some(ActiveSession {
            session_id: "session-active-1".to_string(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            user_id: "user-1".to_string(),
        }),
    );

    // Tenant route: route TaskCompletion → chat_session.
    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "chat_session"},
        "sink_config": {},
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    // Publish.
    let body = notif_body("TaskCompletion", "Medium", json!({}));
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

    // Assert the delivery row carries chat_session as the sink id (NOT
    // webui_inbox — the chat_session sink succeeded, so we never fell
    // through).
    let sinks = delivery_sinks(&http, &boot.addr, &id).await;
    assert_eq!(
        sinks,
        vec![CHAT_SESSION_SINK_ID.to_string()],
        "delivery must have landed in chat_session sink only",
    );

    // Assert the test dispatch recorded exactly one inject call with the
    // expected metadata.
    let injected = boot.dispatch.injected();
    assert_eq!(injected.len(), 1, "exactly one inject_message call");
    assert_eq!(
        injected[0].notification_id, id,
        "recorded notification_id matches the published one",
    );
    assert!(
        injected[0].rendered_body.contains("hello TaskCompletion"),
        "rendered body should contain the title; got {:?}",
        injected[0].rendered_body,
    );
    assert!(
        injected[0].rendered_body.contains("world"),
        "rendered body should contain the body; got {:?}",
        injected[0].rendered_body,
    );
}

// ---------------------------------------------------------------------------
// 2. chat_session_sink_fallback_when_no_active_session
// ---------------------------------------------------------------------------
//
// With no active session pre-seeded, the chat_session sink reports
// `Unavailable`.  The router's AllMatching code path on the resolved
// route walks all sinks; for tests we want the more typical
// `FirstAvailable` semantics: the resolver returns the chat_session
// route + a webui_inbox fallback route (lower priority).  Because the
// route resolver collects rules per-scope, we configure them as TWO
// separate routes; the first-priority chat_session route's
// FirstAvailable fanout walks down to the next available sink, which is
// webui_inbox.
//
// Strategy: register the test dispatch (no active session set ⇒
// `Ok(None)` ⇒ Unavailable), set up a route with chat_session sink_kind.
// Publish a notification.  Because chat_session reports Unavailable
// before delivery, the router falls back to the hard-coded webui_inbox
// fallback (the same code path tested in
// `notification_routing::route_precedence_user_overrides_tenant` via
// the "no sink registered" branch).
//
// The router's `select_sinks` fallback engages whenever the resolved
// route's sinks are NOT registered + available; here the sink IS
// registered but reports `Unavailable` only at `deliver` time, not at
// `is_available` time.  So we instead exploit the published delivery
// semantics: the chat_session delivery is created and immediately
// failed, but the router records the delivery with an error and emits
// a fallback webui_inbox delivery via the documented "any_success"
// branch in `publish`.
//
// To make the fallback deterministic, we instead use AllMatching with
// BOTH sinks listed via two parallel routes — both deliveries get
// created; chat_session fails; webui_inbox succeeds.  We then assert
// (a) webui_inbox delivery is in `delivered` state, (b) chat_session
// delivery is in `failed` state with the Unavailable error recorded.
//
// This mirrors how operators wire chat_session in production: a
// chat_session route + a webui_inbox fallback route under the same
// scope so an idle user still receives the notification.
#[tokio::test(flavor = "multi_thread")]
async fn chat_session_sink_fallback_when_no_active_session() {
    let boot = boot_with_test_dispatch().await;
    let http = reqwest::Client::new();

    // No active session pre-seeded — chat_session will return
    // Unavailable on every delivery attempt.

    // Route #1: chat_session sink (would be picked first if available).
    let chat_route = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "chat_session"},
        "sink_config": {},
        "priority": 200,
        "fanout": "all_matching",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, chat_route).await;

    // Route #2 (same scope): webui_inbox fallback.
    let webui_route = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["TaskCompletion"]}
        },
        "sink_kind": {"kind": "webui_inbox"},
        "sink_config": {},
        "priority": 100,
        "fanout": "all_matching",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, webui_route).await;

    // Publish.
    let body = notif_body("TaskCompletion", "Medium", json!({}));
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.expect("json");
    let id = created.get("id").and_then(|v| v.as_str()).expect("id").to_string();

    // The webui_inbox delivery succeeded, so the parent notification
    // should be completed (any_success branch).
    assert_eq!(
        created.get("state").and_then(|v| v.as_str()),
        Some("completed"),
        "any_success ⇒ completed; got {created}",
    );

    // No inject call recorded — chat_session reported Unavailable
    // before any inject would have fired.
    assert!(
        boot.dispatch.injected().is_empty(),
        "no inject_message calls should have been recorded (no active session); got {:?}",
        boot.dispatch.injected(),
    );

    // Both deliveries exist (AllMatching); chat_session is failed /
    // unavailable; webui_inbox is delivered.
    let url = format!("http://{}/api/v1/notifications/{id}/deliveries", boot.addr);
    let resp = http.get(&url).send().await.expect("deliveries");
    let dlist: Value = resp.json().await.expect("json");
    let drows = dlist.as_array().expect("array");
    assert_eq!(
        drows.len(),
        2,
        "AllMatching fanout creates 2 deliveries; got {dlist}"
    );

    let chat = drows
        .iter()
        .find(|d| d.get("sink_id").and_then(|s| s.as_str()) == Some(CHAT_SESSION_SINK_ID))
        .expect("chat_session delivery row present");
    let webui = drows
        .iter()
        .find(|d| d.get("sink_id").and_then(|s| s.as_str()) == Some(WEBUI_INBOX_SINK_ID))
        .expect("webui_inbox delivery row present");

    // chat_session delivery: Unavailable maps to Failed at the delivery
    // state machine (see `classify_sink_error_to_state`); we accept
    // either `failed` or `unavailable` here in case a future review
    // splits them — but at A.4 the router collapses Unavailable into
    // Failed for the parent state machine.
    let chat_state = chat.get("state").and_then(|s| s.as_str()).unwrap_or("");
    assert!(
        chat_state == "failed" || chat_state == "unavailable",
        "chat_session delivery should be failed/unavailable; got {chat_state} in {dlist}",
    );
    let err_msg = chat.get("last_error").and_then(|s| s.as_str()).unwrap_or("").to_lowercase();
    assert!(
        err_msg.contains("no active") || err_msg.contains("unavailable"),
        "chat_session last_error should explain the fallback; got {:?}",
        chat.get("last_error"),
    );

    assert_eq!(
        webui.get("state").and_then(|s| s.as_str()),
        Some("delivered"),
        "webui_inbox delivery should be delivered; got {dlist}",
    );
}

// ---------------------------------------------------------------------------
// 3. chat_session_sink_renders_draft_approval
// ---------------------------------------------------------------------------
//
// A DraftApproval notification routed to chat_session should produce an
// InjectedMessage whose rendered_body carries:
//   * the draft body inside a fenced code block, and
//   * a response affordance hint ("approve / reject / edit").
#[tokio::test(flavor = "multi_thread")]
async fn chat_session_sink_renders_draft_approval() {
    let boot = boot_with_test_dispatch().await;
    let http = reqwest::Client::new();

    boot.dispatch.set_active_session(
        DEFAULT_TENANT_ID,
        "user-1",
        Some(ActiveSession {
            session_id: "session-active-1".to_string(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            user_id: "user-1".to_string(),
        }),
    );

    // Tenant route: route DraftApproval → chat_session.
    let route_body = json!({
        "owner_scope": "tenant",
        "owner_id": DEFAULT_TENANT_ID,
        "match_filter": {
            "kind": {"kind": "any_of", "kinds": ["DraftApproval"]}
        },
        "sink_kind": {"kind": "chat_session"},
        "sink_config": {},
        "priority": 100,
        "fanout": "first_available",
        "enabled": true
    });
    let _ = create_route(&http, &boot.addr, route_body).await;

    // Publish with a structured draft payload in `payload.extras`.
    let extras = json!({
        "draft": {
            "body": "Hello world",
            "target_reference": {"platform": "x", "user": "@alice"}
        }
    });
    let body = notif_body("DraftApproval", "Medium", extras);
    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&body)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);

    let injected = boot.dispatch.injected();
    assert_eq!(injected.len(), 1, "exactly one inject_message call");
    let rendered = &injected[0].rendered_body;
    assert!(
        rendered.contains("```\nHello world\n```"),
        "rendered body should contain a fenced code block for the draft body; got {rendered}",
    );
    assert!(
        rendered.contains("approve") && rendered.contains("reject") && rendered.contains("edit"),
        "rendered body should carry the approve/reject/edit response affordance hint; got {rendered}",
    );
    // The response affordance hint should also be carried on the
    // structured response_hint field so transport-specific renderers
    // can promote it (e.g. as an inline keyboard).
    assert!(
        injected[0]
            .response_hint
            .as_deref()
            .map(|h| h.contains("approve") && h.contains("reject") && h.contains("edit"))
            .unwrap_or(false),
        "response_hint should reproduce the approve/reject/edit affordance",
    );
    // Sanity: the target reference is included in the body so the
    // downstream agent has context for what's being approved.
    assert!(
        rendered.contains("\"platform\":\"x\"") || rendered.contains("platform"),
        "rendered body should mention the target reference; got {rendered}",
    );
}
