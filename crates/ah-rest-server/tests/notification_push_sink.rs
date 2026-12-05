// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing milestone A.10c: the `push`
//! sink with the Web Push provider, and the `/api/v1/push/*` surface
//! (`specs/Notification-Routing.md` § Per-Sink Configuration Reference →
//! Push, § REST Surface → Push subscriptions). Verification entries from
//! `milestones/Notification-Routing.milestones.org` § A.10c:
//!
//!   1. webpush_payload_decrypts_and_vapid_verifies
//!   2. webpush_gone_subscription_is_deleted
//!   3. webpush_retract_carries_same_tag_and_topic
//!   4. push_subscription_api_is_per_user_and_idempotent
//!
//! **The one substituted component, and why.** A real push service (Google's
//! FCM web endpoint, Mozilla autopush, Apple's web push service) is an
//! external endpoint CI cannot reach and that does not accept test traffic.
//! It is replaced by a `wiremock` server on loopback that only records the
//! requests. Everything a push service would check is then checked here for
//! real: the body is decrypted with the subscriber's private key exactly as
//! a browser does (RFC 8291), and the VAPID JWT is verified against the
//! public key the hub serves, with the push service's origin as audience
//! (RFC 8292). The hub, its store, router, sink and REST surface are the
//! production code over a real SQLite file. A real browser receiving a real
//! push is `webui/e2e-tests/push.spec.ts`.
//!
//! Tests use the per-test SQLite file pattern (NOT `:memory:`).

use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::webpush_crypto::{
    VapidKey, b64url_encode, decrypt_for_subscriber, subscriber_keypair, verify_vapid,
};
use ah_notification_routing::{PUSH_SINK_ID, PushProvider, PushSink, Sink, WebPushProvider};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_push_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct Booted {
    addr: String,
    state: ah_rest_server::state::AppState,
    vapid_public: Option<String>,
    _serve: tokio::task::JoinHandle<()>,
}

/// Boot the real server; with `push`, wire a Web Push provider with a fresh
/// VAPID key exactly as `DefaultServerDependencies` does from the
/// environment (the environment is process-global, so tests inject instead).
async fn boot(push: bool) -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let mut state = deps.into_state();
    let store = state.notification_routes.clone().expect("store must be wired");
    let mut vapid_public = None;
    if push {
        let vapid = VapidKey::generate();
        vapid_public = Some(vapid.public_b64().to_string());
        let provider =
            Arc::new(WebPushProvider::new(vapid, "mailto:ops@example.org").expect("provider"));
        let providers: Vec<Arc<dyn PushProvider>> = vec![provider.clone() as Arc<dyn PushProvider>];
        state
            .notification_sinks
            .register(Arc::new(PushSink::new(store, providers)) as Arc<dyn Sink>);
        state.notification_webpush = Some(provider);
    }
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        state,
        vapid_public,
        _serve: serve,
    }
}

/// A subscriber as a browser holds it: private key, `p256dh` and `auth`.
struct Subscriber {
    private: String,
    p256dh: String,
    auth: String,
    endpoint: String,
}

fn subscriber(push_service: &MockServer, name: &str) -> Subscriber {
    let (private, p256dh) = subscriber_keypair();
    let auth = b64url_encode(&rand_auth());
    Subscriber {
        private,
        p256dh,
        auth,
        endpoint: format!("{}/wpush/{name}", push_service.uri()),
    }
}

fn rand_auth() -> [u8; 16] {
    // 16 bytes that differ per call; uuid v4 is backed by the OS RNG.
    *uuid::Uuid::new_v4().as_bytes()
}

async fn register(
    http: &reqwest::Client,
    addr: &str,
    user: &str,
    sub: &Subscriber,
    device: &str,
) -> reqwest::Response {
    http.post(format!("http://{addr}/api/v1/push/subscriptions"))
        .json(&json!({
            "endpoint": sub.endpoint,
            "keys": { "p256dh": sub.p256dh, "auth": sub.auth },
            "device_id": device,
            "device_label": "Test phone (PWA)",
            "platform": "android",
            "user_id": user,
        }))
        .send()
        .await
        .expect("register")
}

async fn push_route(http: &reqwest::Client, addr: &str, kind: &str, also_inbox: bool) {
    // With the inbox too, the inbox route outranks push, so the inbox
    // delivery is the first one: `/respond` without a sink hint attributes
    // the answer to the first delivered delivery (`record_response`), which
    // makes the push the sibling that gets retracted — "answered elsewhere".
    let routes = if also_inbox {
        vec![json!({ "kind": "webui_inbox" }), json!({ "kind": "push" })]
    } else {
        vec![json!({ "kind": "push" })]
    };
    for (i, sink_kind) in routes.into_iter().enumerate() {
        let resp = http
            .post(format!("http://{addr}/api/v1/notification-routes"))
            .json(&json!({
                "owner_scope": "tenant",
                "owner_id": DEFAULT_TENANT_ID,
                "match_filter": { "kind": { "kind": "any_of", "kinds": [kind] } },
                "sink_kind": sink_kind,
                "sink_config": {},
                "priority": 100 - i as i32,
                "fanout": if also_inbox { "all_matching" } else { "first_available" },
                "enabled": true
            }))
            .send()
            .await
            .expect("route");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::CREATED,
            "{}",
            resp.text().await.unwrap_or_default()
        );
    }
}

async fn publish(
    http: &reqwest::Client,
    addr: &str,
    kind: &str,
    urgency: &str,
    expect_response: bool,
) -> Value {
    let resp = http
        .post(format!("http://{addr}/api/v1/notifications"))
        .json(&json!({
            "recipient": { "kind": "user", "id": "alice" },
            "kind": kind,
            "urgency": urgency,
            "source": { "kind": "infrastructure", "component": "tests" },
            "payload": {
                "title": "Build broke on agents",
                "body": "The landing gate failed on the merged batch.",
                "body_format": "text",
                "attachments": [],
                "extras": { "actions": [{ "id": "open", "title": "Open" }] }
            },
            "expect_response": expect_response,
        }))
        .send()
        .await
        .expect("publish");
    let status = resp.status();
    let body: Value = resp.json().await.expect("json");
    assert_eq!(status, reqwest::StatusCode::CREATED, "publish: {body}");
    body
}

fn header<'a>(req: &'a Request, name: &str) -> &'a str {
    req.headers
        .get(name)
        .unwrap_or_else(|| panic!("{name} header missing"))
        .to_str()
        .expect("utf-8 header")
}

/// Wait until the push service has seen `n` requests (deliveries are
/// synchronous with publish, retractions with respond; the wait only
/// absorbs scheduling).
async fn requests(push_service: &MockServer, n: usize) -> Vec<Request> {
    for _ in 0..50 {
        let got = push_service.received_requests().await.expect("recording on");
        if got.len() >= n {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let got = push_service.received_requests().await.expect("recording on");
    panic!("expected {n} push requests, got {}", got.len());
}

// ---------------------------------------------------------------------------
// 1. webpush_payload_decrypts_and_vapid_verifies
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn webpush_payload_decrypts_and_vapid_verifies() {
    let boot = boot(true).await;
    let http = reqwest::Client::new();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;

    // The key endpoint serves the VAPID public key the browser subscribes with.
    let key: Value = http
        .get(format!("http://{}/api/v1/push/vapid-public-key", boot.addr))
        .send()
        .await
        .expect("key")
        .json()
        .await
        .expect("json");
    assert_eq!(key["key"].as_str(), boot.vapid_public.as_deref());

    let sub = subscriber(&push_service, "alice-phone");
    assert_eq!(
        register(&http, &boot.addr, "alice", &sub, "dev-alice-phone").await.status(),
        201
    );
    push_route(&http, &boot.addr, "TaskFailure", false).await;

    // A Medium notification: normal urgency, the default TTL.
    let created = publish(&http, &boot.addr, "TaskFailure", "Medium", false).await;
    let id = created["id"].as_str().expect("id").to_string();
    let got = requests(&push_service, 1).await;
    let req = &got[0];
    assert_eq!(req.url.path(), "/wpush/alice-phone");
    assert_eq!(header(req, "content-encoding"), "aes128gcm");
    assert_eq!(header(req, "urgency"), "normal");
    assert_eq!(header(req, "ttl"), "3600");
    assert_eq!(header(req, "topic"), id.replace('-', ""));
    assert!(
        header(req, "topic").len() <= 32,
        "RFC 8030 § 5.4: at most 32 characters"
    );
    let origin = push_service.uri();
    let claims = verify_vapid(
        header(req, "authorization"),
        boot.vapid_public.as_deref().unwrap(),
        &origin,
    )
    .expect("VAPID JWT verifies against the served key with the push service as audience");
    assert_eq!(claims["sub"], "mailto:ops@example.org");

    let plain = decrypt_for_subscriber(&req.body, &sub.private, &sub.auth)
        .expect("the subscriber can decrypt it");
    assert!(plain.len() <= 3072, "payload ceiling");
    let payload: Value = serde_json::from_slice(&plain).expect("payload is JSON");
    assert_eq!(payload["v"], 1);
    // The kinds the PWA's service worker reads (Phone-PWA.md § Push): a
    // notification that is not an UrgentCall is a `notification`.
    assert_eq!(payload["kind"], "notification");
    assert_eq!(payload["id"], id);
    assert_eq!(payload["tag"], id);
    assert_eq!(payload["title"], "Build broke on agents");
    assert_eq!(payload["urgency"], "medium");
    assert_eq!(payload["url"], format!("/?notification={id}"));
    // Actions in the Notifications API's shape, `{action, title}`, whatever
    // key the publisher used for the action's name.
    assert_eq!(
        payload["actions"],
        json!([{ "action": "open", "title": "Open" }])
    );
    assert!(payload["delivery_id"].is_string());

    // A High notification: high urgency and a short TTL.
    publish(&http, &boot.addr, "TaskFailure", "High", false).await;
    let got = requests(&push_service, 2).await;
    assert_eq!(header(&got[1], "urgency"), "high");
    assert_eq!(header(&got[1], "ttl"), "45");

    // The subscription records the success.
    let store = boot.state.notification_routes.clone().unwrap();
    let subs = store.list_push_subscriptions(DEFAULT_TENANT_ID, "alice").await.unwrap();
    assert!(subs[0].last_success_at.is_some());
}

// ---------------------------------------------------------------------------
// 2. webpush_gone_subscription_is_deleted
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn webpush_gone_subscription_is_deleted() {
    let boot = boot(true).await;
    let http = reqwest::Client::new();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path("/wpush/old"))
        .respond_with(ResponseTemplate::new(410))
        .mount(&push_service)
        .await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::path("/wpush/flaky"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&push_service)
        .await;
    let old = subscriber(&push_service, "old");
    let flaky = subscriber(&push_service, "flaky");
    assert_eq!(
        register(&http, &boot.addr, "alice", &old, "dev-old").await.status(),
        201
    );
    assert_eq!(
        register(&http, &boot.addr, "alice", &flaky, "dev-flaky").await.status(),
        201
    );
    push_route(&http, &boot.addr, "TaskFailure", false).await;

    let resp = http
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&json!({
            "recipient": { "kind": "user", "id": "alice" },
            "kind": "TaskFailure",
            "urgency": "Medium",
            "source": { "kind": "infrastructure", "component": "tests" },
            "payload": { "title": "t", "body": "b", "body_format": "text", "attachments": [], "extras": {} },
            "expect_response": false,
        }))
        .send()
        .await
        .expect("publish");
    // Neither device accepted it, so the push delivery failed; the router
    // still answers (the last-resort inbox or a failed state), never hangs.
    assert!(
        resp.status().is_success()
            || resp.status().is_server_error()
            || resp.status().is_client_error()
    );
    requests(&push_service, 2).await;

    let store = boot.state.notification_routes.clone().unwrap();
    let subs = store.list_push_subscriptions(DEFAULT_TENANT_ID, "alice").await.unwrap();
    assert_eq!(
        subs.len(),
        1,
        "the 410 subscription is deleted, the 500 one kept: {subs:?}"
    );
    assert_eq!(subs[0].device_id, "dev-flaky");
    assert!(
        subs[0].last_failure.as_deref().is_some_and(|f| f.contains("500")),
        "{subs:?}"
    );
}

// ---------------------------------------------------------------------------
// 3. webpush_retract_carries_same_tag_and_topic
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn webpush_retract_carries_same_tag_and_topic() {
    let boot = boot(true).await;
    let http = reqwest::Client::new();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;
    let sub = subscriber(&push_service, "alice-phone");
    assert_eq!(
        register(&http, &boot.addr, "alice", &sub, "dev-alice-phone").await.status(),
        201
    );
    push_route(&http, &boot.addr, "FeedbackRequest", true).await;

    let created = publish(&http, &boot.addr, "FeedbackRequest", "Medium", true).await;
    let id = created["id"].as_str().unwrap().to_string();
    requests(&push_service, 1).await;

    // Answer elsewhere (the WebUI); the phone's notification is retracted.
    let resp = http
        .post(format!(
            "http://{}/api/v1/notifications/{id}/respond",
            boot.addr
        ))
        .json(&json!({ "kind": "acknowledge" }))
        .send()
        .await
        .expect("respond");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "{}",
        resp.text().await.unwrap_or_default()
    );

    let got = requests(&push_service, 2).await;
    let notify = decrypt_for_subscriber(&got[0].body, &sub.private, &sub.auth).unwrap();
    let retract = decrypt_for_subscriber(&got[1].body, &sub.private, &sub.auth).unwrap();
    let notify: Value = serde_json::from_slice(&notify).unwrap();
    let retract: Value = serde_json::from_slice(&retract).unwrap();
    assert_eq!(retract["kind"], "retract");
    assert_eq!(retract["tag"], notify["tag"]);
    assert_eq!(header(&got[1], "topic"), header(&got[0], "topic"));
}

// ---------------------------------------------------------------------------
// 4. push_subscription_api_is_per_user_and_idempotent
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn push_subscription_api_is_per_user_and_idempotent() {
    let boot = boot(true).await;
    let http = reqwest::Client::new();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;
    let sub = subscriber(&push_service, "alice-phone");

    let first = register(&http, &boot.addr, "alice", &sub, "dev-a").await;
    assert_eq!(first.status(), 201);
    let first: Value = first.json().await.unwrap();
    let again = register(&http, &boot.addr, "alice", &sub, "dev-a").await;
    assert_eq!(again.status(), 200, "re-posting an endpoint is idempotent");
    let again: Value = again.json().await.unwrap();
    assert_eq!(first["id"], again["id"]);

    // Another user cannot take the endpoint over, see it or delete it.
    assert_eq!(
        register(&http, &boot.addr, "bob", &sub, "dev-b").await.status(),
        409
    );
    let bobs: Value = http
        .get(format!(
            "http://{}/api/v1/push/subscriptions?user_id=bob",
            boot.addr
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bobs, json!([]));
    let id = first["id"].as_str().unwrap();
    let del = http
        .delete(format!(
            "http://{}/api/v1/push/subscriptions/{id}?user_id=bob",
            boot.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 404);

    // Alice's list never exposes the keys.
    let alices: Value = http
        .get(format!(
            "http://{}/api/v1/push/subscriptions?user_id=alice",
            boot.addr
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alices.as_array().unwrap().len(), 1);
    assert_eq!(alices[0]["device_id"], "dev-a");
    assert!(alices[0].get("p256dh").is_none() && alices[0].get("auth_secret").is_none());

    // The test push reaches the push service.
    let test = http
        .post(format!(
            "http://{}/api/v1/push/subscriptions/{id}/test?user_id=alice",
            boot.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(test.status(), 202);
    assert_eq!(test.json::<Value>().await.unwrap()["status"], "accepted");
    let got = requests(&push_service, 1).await;
    // The test push is a `notification` the PWA's service worker shows with
    // its title (Phone-PWA.md § Push), not a kind it would replace with its
    // generic fallback.
    let plain = decrypt_for_subscriber(&got[0].body, &sub.private, &sub.auth)
        .expect("the subscriber can decrypt the test push");
    let payload: Value = serde_json::from_slice(&plain).expect("the test push is JSON");
    assert_eq!(payload["kind"], "notification");
    assert_eq!(payload["title"], "Agent Harbor test notification");

    // Malformed subscriptions are refused up front.
    let bad = http
        .post(format!("http://{}/api/v1/push/subscriptions", boot.addr))
        .json(&json!({
            "endpoint": "https://push.example.net/x",
            "keys": { "p256dh": "AAAA", "auth": sub.auth },
            "device_id": "d", "platform": "android", "user_id": "alice",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let plain_http = http
        .post(format!("http://{}/api/v1/push/subscriptions", boot.addr))
        .json(&json!({
            "endpoint": "http://push.example.net/x",
            "keys": { "p256dh": sub.p256dh, "auth": sub.auth },
            "device_id": "d", "platform": "android", "user_id": "alice",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        plain_http.status(),
        400,
        "a non-loopback endpoint must be https"
    );

    // Alice deletes her own.
    let del = http
        .delete(format!(
            "http://{}/api/v1/push/subscriptions/{id}?user_id=alice",
            boot.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 204);
}

/// Without a VAPID key the key endpoint says so, and no push sink exists.
#[tokio::test(flavor = "multi_thread")]
async fn push_is_off_without_a_vapid_key() {
    let boot = boot(false).await;
    let resp = reqwest::get(format!("http://{}/api/v1/push/vapid-public-key", boot.addr))
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    assert!(boot.state.notification_sinks.get(PUSH_SINK_ID).is_none());
}
