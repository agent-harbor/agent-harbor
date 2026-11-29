// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing milestone A.10b: the
//! presence-aware walk over the user's reach order, failover execution, the
//! CommunicationChannel sink, and the notification-preferences routes
//! (`specs/Notification-Routing.md` § Presence-Aware Resolution, § Failover
//! execution, § Built-in Sinks, § REST Surface → Notification preferences).
//! Verification entries from `milestones/Notification-Routing.milestones.org`
//! § A.10b:
//!
//!   1. reach_order_rings_one_target_at_a_time_in_user_order
//!   2. response_retracts_every_notified_target
//!   3. failover_delivers_next_route_and_survives_restart
//!   4. communication_channel_sink_sends_and_retracts_on_telegram (inside 2)
//!
//! **Substituted components, and why.**
//! * The Telegram Bot API is an external service; the channel under test is
//!   the production `TelegramChannel` over `MockTelegramApiClient`, the
//!   in-process Bot API stand-in the Telegram-Chat tests already use, which
//!   records sent and deleted messages.
//! * The push service is a loopback `wiremock` server, as in
//!   `notification_push_sink.rs`, which says why; the hub's Web Push code is
//!   the production code.
//! * Time: the escalation sweep is driven with an explicit clock
//!   (`Escalator::run_once_at`) rather than by sleeping through timeouts, so
//!   "one target per timeout" is asserted exactly and the suite stays fast.
//!   The production sweep is the same function on a 500 ms ticker.
//!
//! The hub, store, resolver, router, escalator and REST surface are the
//! production code over a real SQLite file.

use ah_bot_manager::MockTelegramApiClient;
use ah_core::communication::{ChannelRouter, CommunicationChannel};
use ah_core::telegram_channel::TelegramChannel;
use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::webpush_crypto::{VapidKey, b64url_encode, subscriber_keypair};
use ah_notification_routing::{NewPushSubscription, PushProvider, PushSink, Sink, WebPushProvider};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::notification_reach::CommunicationChannelSink;
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_reach_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct Booted {
    addr: String,
    state: ah_rest_server::state::AppState,
    telegram: Arc<MockTelegramApiClient>,
    _serve: tokio::task::JoinHandle<()>,
}

/// Boot the real server over `db`, with a Telegram channel on the mock Bot
/// API and a Web Push provider; the escalation engine is the one
/// `DefaultServerDependencies` installs.
async fn boot_at(db: String) -> Booted {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: db,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await.expect("deps");
    let mut state = deps.into_state();
    let store = state.notification_routes.clone().expect("store");
    assert!(
        state.notification_sinks.escalator().is_some(),
        "the escalation engine is installed at boot"
    );

    let telegram = Arc::new(MockTelegramApiClient::new());
    let channel: Box<dyn CommunicationChannel> = Box::new(TelegramChannel::from_api(
        telegram.clone(),
        "4242".to_string(),
    ));
    let router = Arc::new(ChannelRouter::new(vec![channel]));
    state
        .notification_sinks
        .register(Arc::new(CommunicationChannelSink::new(router, "telegram")) as Arc<dyn Sink>);

    let provider =
        Arc::new(WebPushProvider::new(VapidKey::generate(), "mailto:ops@example.org").unwrap());
    let providers: Vec<Arc<dyn PushProvider>> = vec![provider.clone() as Arc<dyn PushProvider>];
    state
        .notification_sinks
        .register(Arc::new(PushSink::new(store, providers)) as Arc<dyn Sink>);
    state.notification_webpush = Some(provider);

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Booted {
        addr,
        state,
        telegram,
        _serve: serve,
    }
}

async fn subscribe_phone(boot: &Booted, push_service: &MockServer) {
    let (_, p256dh) = subscriber_keypair();
    let store = boot.state.notification_routes.clone().unwrap();
    store
        .register_push_subscription(
            DEFAULT_TENANT_ID,
            &NewPushSubscription {
                user_id: "alice".into(),
                device_id: "alice-phone".into(),
                device_label: None,
                platform: "android".into(),
                provider: "webpush".into(),
                endpoint: format!("{}/wpush/alice", push_service.uri()),
                p256dh,
                auth_secret: b64url_encode(uuid::Uuid::new_v4().as_bytes()),
            },
        )
        .await
        .unwrap();
}

async fn route(http: &reqwest::Client, addr: &str, body: Value) -> String {
    let resp = http
        .post(format!("http://{addr}/api/v1/notification-routes"))
        .json(&body)
        .send()
        .await
        .expect("route");
    let status = resp.status();
    let v: Value = resp.json().await.expect("json");
    assert_eq!(status, reqwest::StatusCode::CREATED, "{v}");
    v["id"].as_str().unwrap().to_string()
}

async fn presence_route(http: &reqwest::Client, addr: &str, kind: &str, sink_config: Value) {
    route(
        http,
        addr,
        json!({
            "owner_scope": "tenant",
            "owner_id": DEFAULT_TENANT_ID,
            "match_filter": { "kind": { "kind": "any_of", "kinds": [kind] } },
            "sink_kind": { "kind": "presence_aware" },
            "sink_config": sink_config,
            "priority": 100,
            "fanout": "first_available",
            "enabled": true
        }),
    )
    .await;
}

async fn set_reach_order(http: &reqwest::Client, addr: &str, order: Value) -> reqwest::StatusCode {
    http.put(format!(
        "http://{addr}/api/v1/notification-preferences?user_id=alice"
    ))
    .json(&json!({ "reach_order": order }))
    .send()
    .await
    .expect("put prefs")
    .status()
}

async fn publish(http: &reqwest::Client, addr: &str, kind: &str, urgency: &str) -> String {
    let resp = http
        .post(format!("http://{addr}/api/v1/notifications"))
        .json(&json!({
            "recipient": { "kind": "user", "id": "alice" },
            "kind": kind,
            "urgency": urgency,
            "source": { "kind": "infrastructure", "component": "tests" },
            "payload": { "title": "Decide the landing", "body": "The gate is red.", "body_format": "text", "attachments": [], "extras": {} },
            "expect_response": true,
        }))
        .send()
        .await
        .expect("publish");
    let status = resp.status();
    let v: Value = resp.json().await.expect("json");
    assert_eq!(status, reqwest::StatusCode::CREATED, "{v}");
    v["id"].as_str().unwrap().to_string()
}

async fn sinks_delivered(boot: &Booted, id: &str) -> Vec<String> {
    let store = boot.state.notification_routes.clone().unwrap();
    store
        .list_deliveries(uuid::Uuid::parse_str(id).unwrap())
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.sink_id)
        .collect()
}

async fn sweep_at(boot: &Booted, secs_from_now: i64) {
    let esc = boot.state.notification_sinks.escalator().expect("escalator");
    esc.run_once_at(Utc::now() + chrono::Duration::seconds(secs_from_now))
        .await
        .expect("sweep");
}

// ---------------------------------------------------------------------------
// 1. reach_order_rings_one_target_at_a_time_in_user_order
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn reach_order_rings_one_target_at_a_time_in_user_order() {
    let boot = boot_at(fresh_db_path()).await;
    let http = reqwest::Client::new();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;
    subscribe_phone(&boot, &push_service).await;
    presence_route(
        &http,
        &boot.addr,
        "FeedbackRequest",
        json!({ "step_timeout_secs": 30, "critical_step_timeout_secs": 10 }),
    )
    .await;

    // The user's order: Telegram first, then the phone. A target with
    // nothing behind it (an unknown device) is skipped at once.
    assert_eq!(
        set_reach_order(
            &http,
            &boot.addr,
            json!(["push:not-a-device", "channel:telegram", "push"])
        )
        .await,
        reqwest::StatusCode::OK
    );
    let id = publish(&http, &boot.addr, "FeedbackRequest", "High").await;
    assert_eq!(
        boot.telegram.outbox().len(),
        1,
        "Telegram is notified first"
    );
    assert!(
        push_service.received_requests().await.unwrap().is_empty(),
        "the phone does not ring yet"
    );
    let delivered = sinks_delivered(&boot, &id).await;
    assert!(
        delivered.contains(&"webui_inbox".to_string()),
        "the inbox always gets it: {delivered:?}"
    );

    // Before Telegram's 30 s are up, nothing moves.
    sweep_at(&boot, 20).await;
    assert!(push_service.received_requests().await.unwrap().is_empty());
    // After them, the phone rings — and only then.
    sweep_at(&boot, 31).await;
    assert_eq!(push_service.received_requests().await.unwrap().len(), 1);
    assert_eq!(
        boot.telegram.outbox().len(),
        1,
        "Telegram is not notified again"
    );

    // Critical walks the same order, with the short timeout.
    let _critical = publish(&http, &boot.addr, "FeedbackRequest", "Critical").await;
    assert_eq!(boot.telegram.outbox().len(), 2);
    assert_eq!(
        push_service.received_requests().await.unwrap().len(),
        1,
        "never every target at once"
    );
    sweep_at(&boot, 11).await;
    assert_eq!(push_service.received_requests().await.unwrap().len(), 2);

    // An invalid order is refused, and the stored one stands.
    assert_eq!(
        set_reach_order(&http, &boot.addr, json!(["fax"])).await,
        reqwest::StatusCode::BAD_REQUEST
    );
    let prefs: Value = http
        .get(format!(
            "http://{}/api/v1/notification-preferences?user_id=alice",
            boot.addr
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prefs["reach_order"][1], "channel:telegram");
}

// ---------------------------------------------------------------------------
// 2. response_retracts_every_notified_target (and the Telegram sink retracts)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn response_retracts_every_notified_target() {
    let boot = boot_at(fresh_db_path()).await;
    let http = reqwest::Client::new();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;
    subscribe_phone(&boot, &push_service).await;
    presence_route(
        &http,
        &boot.addr,
        "FeedbackRequest",
        json!({ "step_timeout_secs": 30 }),
    )
    .await;
    set_reach_order(&http, &boot.addr, json!(["channel:telegram", "push"])).await;

    let id = publish(&http, &boot.addr, "FeedbackRequest", "High").await;
    sweep_at(&boot, 31).await;
    assert_eq!(push_service.received_requests().await.unwrap().len(), 1);

    // A decline on the second target retracts the first and stops the walk.
    let resp = http
        .post(format!(
            "http://{}/api/v1/notifications/{id}/respond",
            boot.addr
        ))
        .json(&json!({ "kind": "acknowledge" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "{}",
        resp.text().await.unwrap_or_default()
    );
    assert_eq!(
        boot.telegram.deleted_messages().len(),
        1,
        "the Telegram message is retracted"
    );
    let pushes = push_service.received_requests().await.unwrap().len();
    assert_eq!(pushes, 2, "the phone gets a retract push");

    // The walk is over: a later sweep notifies nothing more.
    sweep_at(&boot, 3600).await;
    assert_eq!(
        push_service.received_requests().await.unwrap().len(),
        pushes
    );
    assert_eq!(boot.telegram.outbox().len(), 1);
}

// ---------------------------------------------------------------------------
// 3. failover_delivers_next_route_and_survives_restart
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn failover_delivers_next_route_and_survives_restart() {
    let db = fresh_db_path();
    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;
    let id = {
        let boot = boot_at(db.clone()).await;
        let http = reqwest::Client::new();
        subscribe_phone(&boot, &push_service).await;
        // The failover target: a disabled-by-filter route to push (it
        // matches nothing on its own; the chain names it).
        let next = route(
            &http,
            &boot.addr,
            json!({
                "owner_scope": "tenant",
                "owner_id": DEFAULT_TENANT_ID,
                "match_filter": { "kind": { "kind": "any_of", "kinds": ["QuotaExceeded"] } },
                "sink_kind": { "kind": "push" },
                "sink_config": {},
                "priority": 1,
                "fanout": "first_available",
                "enabled": true
            }),
        )
        .await;
        // The driver: Telegram, failing over to that route after 60 s.
        route(
            &http,
            &boot.addr,
            json!({
                "owner_scope": "tenant",
                "owner_id": DEFAULT_TENANT_ID,
                "match_filter": { "kind": { "kind": "any_of", "kinds": ["FeedbackRequest"] } },
                "sink_kind": { "kind": "communication_channel", "id": "telegram" },
                "sink_config": {},
                "priority": 100,
                "fanout": "first_available",
                "failover": { "timeout_secs": 60, "next_route_id": next, "max_escalations": 1 },
                "enabled": true
            }),
        )
        .await;
        let id = publish(&http, &boot.addr, "FeedbackRequest", "High").await;
        assert_eq!(boot.telegram.outbox().len(), 1);
        sweep_at(&boot, 30).await;
        assert!(
            push_service.received_requests().await.unwrap().is_empty(),
            "not before the timeout"
        );
        id
        // The server goes away here, mid-wait.
    };

    // A fresh server over the same database resumes the chain.
    let boot = boot_at(db).await;
    let store = boot.state.notification_routes.clone().unwrap();
    let row = store
        .get_escalation(DEFAULT_TENANT_ID, uuid::Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    assert!(row.is_some(), "the pending escalation survived the restart");
    sweep_at(&boot, 61).await;
    assert_eq!(
        push_service.received_requests().await.unwrap().len(),
        1,
        "the failover route fired"
    );

    // max_escalations = 1: the chain stops there.
    sweep_at(&boot, 3600).await;
    assert_eq!(push_service.received_requests().await.unwrap().len(), 1);
    assert!(
        store
            .get_escalation(DEFAULT_TENANT_ID, uuid::Uuid::parse_str(&id).unwrap())
            .await
            .unwrap()
            .is_none()
    );
}
