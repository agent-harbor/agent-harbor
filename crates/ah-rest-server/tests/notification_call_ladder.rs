// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Notification-Routing milestone A.10d: an urgent
//! call rings the screen the user is at, then their phone, then their chat
//! channel, one at a time, and an answer anywhere stops it everywhere
//! (`specs/Notification-Routing.md` § Presence-Aware Resolution, § REST
//! Surface → Notification stream; `specs/Voice-Channel.md` § Urgent Calls).
//! Verification entries from `milestones/Notification-Routing.milestones.org`
//! § A.10d:
//!
//!   1. urgent_call_rings_screen_then_phone_then_channel_in_turn
//!   2. answer_on_phone_retracts_screen_and_channel_within_one_second
//!   3. away_user_goes_straight_to_push
//!
//! **Substituted components, and why** (as in `notification_reach_order.rs`):
//! the Telegram Bot API is the in-process `MockTelegramApiClient` behind the
//! production `TelegramChannel`; the push service is a loopback `wiremock`
//! server; the escalation sweep is driven with an explicit clock. The screen
//! is a real client: an attention report over HTTP and the real SSE stream,
//! read by a reqwest client. Everything else is production code over a real
//! SQLite file.

use ah_bot_manager::MockTelegramApiClient;
use ah_core::communication::{ChannelRouter, CommunicationChannel};
use ah_core::telegram_channel::TelegramChannel;
use ah_local_db::DEFAULT_TENANT_ID;
use ah_notification_routing::webpush_crypto::{
    VapidKey, b64url_encode, decrypt_for_subscriber, subscriber_keypair,
};
use ah_notification_routing::{NewPushSubscription, PushProvider, PushSink, Sink, WebPushProvider};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::notification_reach::CommunicationChannelSink;
use chrono::Utc;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_notif_call_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct Booted {
    addr: String,
    state: ah_rest_server::state::AppState,
    telegram: Arc<MockTelegramApiClient>,
    push_service: MockServer,
    /// The phone's subscription keys, to read what the hub pushed to it.
    subscriber_private: String,
    subscriber_auth: String,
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
    let mut state = deps.into_state();
    let store = state.notification_routes.clone().expect("store");

    let telegram = Arc::new(MockTelegramApiClient::new());
    let channel: Box<dyn CommunicationChannel> = Box::new(TelegramChannel::from_api(
        telegram.clone(),
        "4242".to_string(),
    ));
    state.notification_sinks.register(Arc::new(CommunicationChannelSink::new(
        Arc::new(ChannelRouter::new(vec![channel])),
        "telegram",
    )) as Arc<dyn Sink>);

    let push_service = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&push_service)
        .await;
    let provider =
        Arc::new(WebPushProvider::new(VapidKey::generate(), "mailto:ops@example.org").unwrap());
    state.notification_sinks.register(Arc::new(PushSink::new(
        store.clone(),
        vec![provider.clone() as Arc<dyn PushProvider>],
    )) as Arc<dyn Sink>);
    state.notification_webpush = Some(provider);
    let (subscriber_private, p256dh) = subscriber_keypair();
    let subscriber_auth = b64url_encode(uuid::Uuid::new_v4().as_bytes());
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
                auth_secret: subscriber_auth.clone(),
            },
        )
        .await
        .unwrap();

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let booted = Booted {
        addr,
        state,
        telegram,
        push_service,
        subscriber_private,
        subscriber_auth,
        _serve: serve,
    };
    // The operator's order: screen, phone, Telegram.
    let resp = reqwest::Client::new()
        .put(format!(
            "http://{}/api/v1/notification-preferences?user_id=alice",
            booted.addr
        ))
        .json(&json!({ "reach_order": ["screen", "push", "channel:telegram"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    booted
}

async fn at_screen(boot: &Booted, client: &str) {
    let resp = reqwest::Client::new()
        .put(format!("http://{}/api/v1/ui/clients/{client}?user_id=alice", boot.addr))
        .json(&json!({
            "device_id": "laptop", "device_label": null, "surface": "webui", "front_end_id": "ah-webui",
            "visible": true, "focused": true, "last_input_at": Utc::now().to_rfc3339(),
            "locked": false, "push_subscription_id": null,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

/// A client's notification stream, read event by event.
struct Stream {
    resp: reqwest::Response,
    buf: String,
}

impl Stream {
    async fn open(boot: &Booted, client: &str) -> Self {
        let resp = reqwest::Client::new()
            .get(format!(
                "http://{}/api/v1/notifications/stream?client_id={client}&user_id=alice",
                boot.addr
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let mut s = Self {
            resp,
            buf: String::new(),
        };
        let (name, _) = s.next(Duration::from_secs(5)).await.expect("snapshot");
        assert_eq!(name, "snapshot");
        s
    }

    /// The next named event and its JSON data, skipping keep-alives.
    async fn next(&mut self, wait: Duration) -> Option<(String, Value)> {
        let deadline = Instant::now() + wait;
        loop {
            while let Some(end) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..end + 2).collect();
                let mut name = None;
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("event:") {
                        name = Some(v.trim().to_string());
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data.push_str(v.trim_start());
                    }
                }
                if let Some(name) = name {
                    return Some((name, serde_json::from_str(&data).unwrap_or(Value::Null)));
                }
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            match tokio::time::timeout(left, self.resp.chunk()).await {
                Ok(Ok(Some(chunk))) => self.buf.push_str(&String::from_utf8_lossy(&chunk)),
                _ => return None,
            }
        }
    }
}

async fn publish_call(boot: &Booted) -> String {
    let resp = reqwest::Client::new()
        .post(format!("http://{}/api/v1/notifications", boot.addr))
        .json(&json!({
            "recipient": { "kind": "user", "id": "alice" },
            "kind": "UrgentCall",
            "urgency": "High",
            "source": { "kind": "infrastructure", "component": "tests" },
            "payload": {
                "title": "Agent Harbor is calling: the release is failing",
                "body": "Production deploy is red; a rollback decision is needed.",
                "body_format": "text", "attachments": [],
                "extras": { "actions": [{ "id": "answer", "title": "Answer" }, { "id": "decline", "title": "Decline" }] }
            },
            "expect_response": true,
        }))
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let v: Value = resp.json().await.unwrap();
    assert_eq!(status, 201, "{v}");
    v["id"].as_str().unwrap().to_string()
}

/// The payloads the phone received, decrypted as its browser would.
async fn push_payloads(boot: &Booted) -> Vec<Value> {
    boot.push_service
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|req| {
            let plain =
                decrypt_for_subscriber(&req.body, &boot.subscriber_private, &boot.subscriber_auth)
                    .expect("the phone can decrypt its push");
            serde_json::from_slice(&plain).expect("a push payload is JSON")
        })
        .collect()
}

async fn pushes(boot: &Booted) -> usize {
    boot.push_service.received_requests().await.unwrap().len()
}

/// Sweep `offset_secs` after the call's current step deadline (negative:
/// before it), as recorded in its escalation row. Relative to the recorded
/// deadline rather than the wall clock: on a loaded host more than a second
/// can pass between publishing and sweeping, and a sweep at "now + 44 s" then
/// lands after a 45 s deadline set at publish time.
async fn sweep_at_deadline(boot: &Booted, id: &str, offset_secs: i64) {
    let store = boot.state.notification_routes.as_ref().expect("the notification store");
    let row = store
        .get_escalation(
            DEFAULT_TENANT_ID,
            uuid::Uuid::parse_str(id).expect("a notification id"),
        )
        .await
        .expect("read the escalation")
        .expect("the call's walk is recorded");
    let esc = boot.state.notification_sinks.escalator().expect("escalator");
    esc.run_once_at(row.deadline + chrono::Duration::seconds(offset_secs))
        .await
        .expect("sweep");
}

// ---------------------------------------------------------------------------
// 1. urgent_call_rings_screen_then_phone_then_channel_in_turn
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn urgent_call_rings_screen_then_phone_then_channel_in_turn() {
    let boot = boot().await;
    at_screen(&boot, "tab-1").await;
    let mut stream = Stream::open(&boot, "tab-1").await;

    let id = publish_call(&boot).await;
    let (name, event) = stream.next(Duration::from_secs(5)).await.expect("the screen rings");
    assert_eq!(name, "delivered");
    assert_eq!(event["notification_id"], id);
    assert_eq!(event["kind"], "UrgentCall");
    let until: chrono::DateTime<Utc> = event["ring"]["until"].as_str().unwrap().parse().unwrap();
    let ring = until - Utc::now();
    assert!(
        ring > chrono::Duration::seconds(40) && ring <= chrono::Duration::seconds(45),
        "rings for the 45 s target timeout: {ring}"
    );
    assert_eq!(event["actions"][0]["id"], "answer");
    assert_eq!(pushes(&boot).await, 0, "only the screen rings");
    assert!(boot.telegram.outbox().is_empty());

    // Within the screen's 45 s nothing else moves; after them, the phone.
    sweep_at_deadline(&boot, &id, -1).await;
    assert_eq!(pushes(&boot).await, 0);
    sweep_at_deadline(&boot, &id, 1).await;
    assert_eq!(pushes(&boot).await, 1, "then the phone");
    assert!(boot.telegram.outbox().is_empty());

    // After the phone's 45 s, Telegram — once, with the call link.
    sweep_at_deadline(&boot, &id, 1).await;
    let sent = boot.telegram.outbox();
    assert_eq!(sent.len(), 1, "then the chat channel");
    assert_eq!(pushes(&boot).await, 1);
}

// ---------------------------------------------------------------------------
// 2. answer_on_phone_retracts_screen_and_channel_within_one_second
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn answer_on_phone_retracts_screen_and_channel_within_one_second() {
    let boot = boot().await;
    at_screen(&boot, "tab-1").await;
    let mut stream = Stream::open(&boot, "tab-1").await;
    let id = publish_call(&boot).await;
    let (_, delivered) = stream.next(Duration::from_secs(5)).await.expect("rings");
    sweep_at_deadline(&boot, &id, 1).await;
    sweep_at_deadline(&boot, &id, 1).await;
    assert_eq!((pushes(&boot).await, boot.telegram.outbox().len()), (1, 1));

    let started = Instant::now();
    let resp = reqwest::Client::new()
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
        200,
        "{}",
        resp.text().await.unwrap_or_default()
    );
    let (name, retracted) =
        stream.next(Duration::from_secs(1)).await.expect("the screen stops within 1 s");
    assert!(started.elapsed() <= Duration::from_secs(1));
    assert_eq!(name, "retracted");
    assert_eq!(retracted["delivery_id"], delivered["delivery_id"]);
    assert_eq!(
        boot.telegram.deleted_messages().len(),
        1,
        "the Telegram message is withdrawn"
    );
    assert_eq!(pushes(&boot).await, 2, "the phone gets a retract push");

    // A client reconnecting now sees nothing open.
    let mut again = Stream::open(&boot, "tab-1").await;
    assert!(again.next(Duration::from_millis(300)).await.is_none());
}

// ---------------------------------------------------------------------------
// 3. away_user_goes_straight_to_push
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn away_user_goes_straight_to_push() {
    let boot = boot().await;
    // No client has reported: the user is at no screen.
    publish_call(&boot).await;
    assert_eq!(pushes(&boot).await, 1, "the first ring is the phone");
    assert!(boot.telegram.outbox().is_empty());
    // An UrgentCall reaches the phone as a `call`, which the PWA's service
    // worker keeps showing until it is answered, declined or retracted, with
    // its actions in the Notifications API's shape (Phone-PWA.md § Push).
    let payload = &push_payloads(&boot).await[0];
    assert_eq!(payload["kind"], "call");
    assert_eq!(
        payload["actions"],
        json!([{ "action": "answer", "title": "Answer" }, { "action": "decline", "title": "Decline" }])
    );
}
