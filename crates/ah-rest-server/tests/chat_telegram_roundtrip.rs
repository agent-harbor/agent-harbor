// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration test for the Telegram-style chat dispatcher.
//!
//! Exercises the exact code path an end user hits when they register a
//! Telegram bot via `ah manager join telegram` and then send the bot a
//! message:
//!
//! 1. A `tempdir` workspace gets `.ah/channels.toml` written with a
//!    Telegram channel pinned to `chat_id=42`.
//! 2. A wiremock server stands in for `api.telegram.org`; the test points
//!    `TelegramChannel` at it via the `AH_TELEGRAM_BASE_URL` env var.
//! 3. The real `ah_rest_server::Server::with_state` is booted in-process
//!    against an in-memory SQLite database.  Its dispatcher's
//!    `MessageHandler` is swapped for a scripted one that returns a known
//!    reply.
//! 4. The wiremock instance is scripted to return one Telegram-style
//!    `getUpdates` response with a `chat_id=42` message, then empty results.
//! 5. The test waits for wiremock to receive a `sendMessage` POST and
//!    asserts the reply round-tripped: payload `chat_id`, text content,
//!    and `reply_to_message_id` (threaded reply set from the inbound
//!    message_id) are all correct.
//!
//! This is the cross-suite integration test described in
//! `docs/contributors/Designing-Automated-Tests.md` for "REST endpoint"
//! changes that add a long-running background task.
//!
//! `AH_TELEGRAM_BASE_URL` is process-global, so the test must run
//! serially with respect to any other test that reads the same env var.
//! `#[serial_test::serial]` enforces that.

use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BOT_TOKEN: &str = "test-token";
const CHAT_ID: i64 = 42;
const INBOUND_MESSAGE_ID: i64 = 777;

fn write_channels_toml(workspace_root: &std::path::Path) {
    let ah_dir = workspace_root.join(".ah");
    std::fs::create_dir_all(&ah_dir).unwrap();
    let toml = format!(
        r#"[channels.telegram]
channel_type = "telegram"
registered_at = "2026-05-31T00:00:00Z"

[channels.telegram.config]
bot_token = "{BOT_TOKEN}"
chat_id = "{CHAT_ID}"
"#
    );
    std::fs::write(ah_dir.join("channels.toml"), toml).unwrap();
}

/// First request to `getUpdates` returns one message; later requests return
/// an empty result.  Wiremock matches Mocks by registration order, so a
/// custom [`Respond`] impl that switches on a counter is the simplest way
/// to encode "one message then empty" within a single mock.
struct GetUpdatesResponder {
    counter: Arc<AtomicUsize>,
}

impl wiremock::Respond for GetUpdatesResponder {
    fn respond(&self, _req: &wiremock::Request) -> ResponseTemplate {
        let n = self.counter.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": [{
                    "update_id": 1,
                    "message": {
                        "message_id": INBOUND_MESSAGE_ID,
                        "from": { "id": 1001, "username": "alice" },
                        "chat": { "id": CHAT_ID },
                        "date": 1700000000_i64,
                        "text": "hello agent harbor"
                    }
                }]
            }))
        } else {
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "ok": true, "result": [] }))
                // Slow the polling down so wiremock doesn't burn CPU after
                // the message has been delivered.
                .set_delay(Duration::from_millis(200))
        }
    }
}

async fn mount_get_updates(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path_regex(r"^/bot.*/getUpdates$"))
        .respond_with(GetUpdatesResponder {
            counter: Arc::new(AtomicUsize::new(0)),
        })
        .mount(server)
        .await;
}

async fn mount_send_message(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path_regex(r"^/bot.*/sendMessage$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "ok": true, "result": { "message_id": 99 } })),
        )
        .mount(server)
        .await;
}

/// Poll wiremock until the `sendMessage` endpoint receives at least one
/// request, or `timeout` elapses.
async fn wait_for_send(server: &MockServer, timeout: Duration) -> Option<wiremock::Request> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let received = server.received_requests().await.unwrap_or_default();
        if let Some(req) = received.into_iter().find(|r| {
            r.method.as_str().eq_ignore_ascii_case("POST") && r.url.path().ends_with("/sendMessage")
        }) {
            return Some(req);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn telegram_inbound_reaches_agent_and_reply_is_sent() {
    let _ = tracing_subscriber::fmt::try_init();

    // ---- Set up the workspace and wiremock ----
    let workspace = TempDir::new().expect("tempdir");
    write_channels_toml(workspace.path());

    let telegram_mock = MockServer::start().await;
    mount_get_updates(&telegram_mock).await;
    mount_send_message(&telegram_mock).await;

    // SAFETY: env var mutation is process-global; the test is `#[serial]`
    // to avoid races with other tests reading AH_TELEGRAM_BASE_URL.
    unsafe {
        std::env::set_var("AH_TELEGRAM_BASE_URL", telegram_mock.uri());
    }

    // Sanity: the registry should load with one telegram channel.
    {
        let registry = ah_core::channel_registry::ChannelRegistry::load(workspace.path());
        assert_eq!(
            registry.channels.len(),
            1,
            "test channels.toml didn't parse cleanly: {:?}",
            registry.channels
        );
        let reg = registry.channels.get("telegram").expect("telegram registration missing");
        assert_eq!(
            reg.config.get("chat_id").map(String::as_str),
            Some("42"),
            "chat_id config not persisted as expected: {:?}",
            reg.config
        );
    }

    // ---- Build the REST server in-process ----
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        workspace_root: Some(workspace.path().to_path_buf()),
        ..ServerConfig::default()
    };

    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let (handler, _seen_rx) =
        ScriptedHandler::new([Some(HandlerReply::text("ack from the integration test"))]);

    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // ---- Drive the loop and assert ----
    let send_req = match wait_for_send(&telegram_mock, Duration::from_secs(15)).await {
        Some(req) => req,
        None => {
            let received = telegram_mock.received_requests().await.unwrap_or_default();
            let summary: Vec<String> = received
                .iter()
                .map(|r| format!("{} {}", r.method.as_str(), r.url.path()))
                .collect();
            panic!(
                "Telegram sendMessage never invoked; wiremock saw {} request(s): {summary:?}",
                received.len()
            );
        }
    };

    let body: serde_json::Value =
        serde_json::from_slice(&send_req.body).expect("Telegram sendMessage body should be JSON");
    assert_eq!(
        body["chat_id"].as_str().unwrap_or_default(),
        CHAT_ID.to_string(),
        "outbound chat_id must match the registered chat"
    );
    let text = body["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("ack from the integration test"),
        "outbound text should contain the scripted reply, got: {text}"
    );
    assert_eq!(
        body["reply_to_message_id"].as_i64(),
        Some(INBOUND_MESSAGE_ID),
        "outbound must thread off the inbound message_id"
    );

    serve_handle.abort();
    drop(telegram_mock);

    // Cleanup env var.
    unsafe {
        std::env::remove_var("AH_TELEGRAM_BASE_URL");
    }
}
