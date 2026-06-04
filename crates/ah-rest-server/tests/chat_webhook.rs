// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 verification: webhook routing under the unified
//! `/api/v1/chat/{network}/webhook/{secret}` path.
//!
//! Two tests live here:
//!   * `chat_webhook_routes_by_network_segment` — happy path for the
//!     telegram network plus 404s for unknown networks and unknown
//!     secrets.
//!   * `legacy_telegram_routes_return_404` — every old M2-M5 route now
//!     returns 404 (no aliasing; the cutover is clean).

use ah_bot_manager::{
    ChannelStore, ChannelUpdate, Chat, CreateChannelParams, Message, MockTelegramApiClient,
    SupervisorChannelRow, TelegramApiClient, Update, User, WebhookInboxRegistry,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext, TenantId};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::ChannelRowApiClientResolver;
use std::sync::Arc;
use std::time::Duration;

fn default_tenant() -> TenantContext {
    TenantContext::new(TenantId::new(DEFAULT_TENANT_ID).expect("default tenant id"))
}

fn telegram_params(chat_id: &str, token: &str) -> CreateChannelParams {
    CreateChannelParams {
        channel_type: "telegram".to_string(),
        chat_id: Some(chat_id.to_string()),
        token: Some(token.to_string()),
        ..Default::default()
    }
}

fn make_update(update_id: i64, chat_id: i64, user_id: i64, text: &str) -> Update {
    Update {
        update_id,
        message: Some(Message {
            message_id: update_id * 10,
            from: Some(User {
                id: user_id,
                is_bot: Some(false),
                username: Some(format!("user{user_id}")),
                first_name: None,
                last_name: None,
            }),
            chat: Chat {
                id: chat_id,
                r#type: Some("private".to_string()),
            },
            date: 1700000000,
            text: Some(text.to_string()),
            entities: Vec::new(),
            reply_to_message: None,
        }),
    }
}

struct SingleMockResolver(Arc<MockTelegramApiClient>);
impl ChannelRowApiClientResolver for SingleMockResolver {
    fn resolve(&self, _row: &SupervisorChannelRow) -> Arc<dyn TelegramApiClient> {
        self.0.clone() as Arc<dyn TelegramApiClient>
    }
}

async fn bring_up_server(
    api_per_row: Arc<dyn ChannelRowApiClientResolver>,
    handler: Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
) -> (
    Arc<dyn ChannelStore>,
    Arc<WebhookInboxRegistry>,
    Arc<dyn ah_bot_manager::ChannelChangeNotifier>,
    String,
    tokio::task::JoinHandle<()>,
) {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    config.public_base_url = Some("https://example.test".to_string());
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    state.telegram_api_per_row = Some(api_per_row);
    let store = state.channel_store.clone();
    let webhook_inboxes = state.webhook_inboxes.clone();
    let notifier = state.channel_change_notifier.clone();

    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (store, webhook_inboxes, notifier, url, serve)
}

/// `chat_webhook_routes_by_network_segment` — POST to the unified
/// `/api/v1/chat/{network}/webhook/{secret}` URL with a real Telegram
/// update payload reaches the dispatcher; the per-row
/// `MockTelegramApiClient` outbox confirms the reply landed.  Unknown
/// network segments and unknown secrets both return 404.
#[tokio::test(flavor = "multi_thread")]
async fn chat_webhook_routes_by_network_segment() {
    let mock = Arc::new(MockTelegramApiClient::new());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(SingleMockResolver(mock.clone()));

    let (handler, _seen_rx) = ScriptedHandler::new(
        std::iter::repeat_with(|| Some(HandlerReply::text("chat-webhook-saw-it"))).take(4),
    );
    let (store, webhook_inboxes, notifier, base_url, _serve) = bring_up_server(
        resolver,
        handler.clone() as Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
    )
    .await;

    let tenant = default_tenant();
    let row = store
        .create(&tenant, &telegram_params("4242", "tok-m6"))
        .await
        .expect("create row");
    let row_id = row.record.id.clone();
    let secret = "deadbeefcafebabe1234567890abcdef";
    store
        .update(
            &tenant,
            &row_id,
            &ChannelUpdate {
                transport: Some("webhook".to_string()),
                webhook_secret: Some(Some(secret.to_string())),
                webhook_url: Some(Some(format!(
                    "https://example.test/api/v1/chat/telegram/webhook/{secret}"
                ))),
                ..Default::default()
            },
        )
        .await
        .expect("flip to webhook");

    // Notify the supervisor so it spawns a worker without waiting on
    // the 30s backstop poller.
    let _ = notifier
        .publish(ah_bot_manager::ChannelChangeEvent::Inserted {
            channel_id: row_id.clone(),
            tenant_id: tenant.tenant_id().as_str().to_string(),
        })
        .await;

    // Wait for the worker's inbox registration.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if webhook_inboxes.channel_ids().await.iter().any(|id| id == &row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "webhook worker never registered inbox; ids={:?}",
                webhook_inboxes.channel_ids().await
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let client = reqwest::Client::new();

    // (a) Happy path — POST under /api/v1/chat/telegram/webhook/{secret}.
    let resp = client
        .post(format!("{base_url}/api/v1/chat/telegram/webhook/{secret}"))
        .json(&make_update(1, 4242, 9999, "hello via chat webhook"))
        .send()
        .await
        .expect("post webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "happy-path webhook POST must return 200"
    );

    // The dispatcher's reply lands on the per-row mock's outbox.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !mock.outbox().is_empty() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("no reply on the mock outbox after webhook POST");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let outbox = mock.outbox();
    assert_eq!(
        outbox[0].chat_id, "4242",
        "reply must target the inbound chat_id"
    );
    assert!(
        outbox[0].text.contains("chat-webhook-saw-it"),
        "reply text must come from the scripted handler; got {:?}",
        outbox[0].text
    );

    // (b) Unknown network segment → 404.
    let resp = client
        .post(format!("{base_url}/api/v1/chat/slack/webhook/{secret}"))
        .json(&make_update(2, 4242, 9999, "wrong network"))
        .send()
        .await
        .expect("post unknown-network");
    assert_eq!(
        resp.status().as_u16(),
        404,
        "unknown network segment must return 404; got {}",
        resp.status()
    );

    // (c) Unknown secret under telegram → 404.
    let resp = client
        .post(format!(
            "{base_url}/api/v1/chat/telegram/webhook/wrongsecretwrongsecretwrongsecre"
        ))
        .json(&make_update(3, 4242, 9999, "wrong secret"))
        .send()
        .await
        .expect("post unknown-secret");
    assert_eq!(
        resp.status().as_u16(),
        404,
        "unknown secret must return 404; got {}",
        resp.status()
    );
}

/// `legacy_telegram_routes_return_404` — every M2-M5 route that the M6
/// rename retired now returns 404.  Confirms the cutover is clean —
/// no aliasing.
#[tokio::test(flavor = "multi_thread")]
async fn legacy_telegram_routes_return_404() {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let _serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::new();

    // POST /api/v1/telegram/start-tokens
    let r = client
        .post(format!("{url}/api/v1/telegram/start-tokens"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("post legacy start-tokens");
    assert_eq!(
        r.status().as_u16(),
        404,
        "legacy /api/v1/telegram/start-tokens must return 404"
    );

    // GET /api/v1/telegram/bindings
    let r = client
        .get(format!("{url}/api/v1/telegram/bindings"))
        .send()
        .await
        .expect("get legacy bindings");
    assert_eq!(
        r.status().as_u16(),
        404,
        "legacy /api/v1/telegram/bindings must return 404"
    );

    // DELETE /api/v1/telegram/bindings/{some_id}
    let r = client
        .delete(format!("{url}/api/v1/telegram/bindings/12345"))
        .send()
        .await
        .expect("delete legacy binding");
    assert_eq!(
        r.status().as_u16(),
        404,
        "legacy /api/v1/telegram/bindings/{{id}} must return 404"
    );

    // POST /api/v1/channels/telegram/webhook/{secret}
    let r = client
        .post(format!(
            "{url}/api/v1/channels/telegram/webhook/deadbeefcafebabe1234567890abcdef"
        ))
        .json(&serde_json::json!({"update_id": 1}))
        .send()
        .await
        .expect("post legacy webhook");
    assert_eq!(
        r.status().as_u16(),
        404,
        "legacy /api/v1/channels/telegram/webhook must return 404"
    );

    // POST /api/v1/__test/telegram/push (test-mocks only; mock route
    // was renamed in M6).  When test-mocks is enabled this returns 404
    // for the old path; when test-mocks is off, the new path also
    // returns 404 — either way, the legacy path must NOT route.
    let r = client
        .post(format!("{url}/api/v1/__test/telegram/push"))
        .json(&serde_json::json!({"update_id": 1}))
        .send()
        .await
        .expect("post legacy test push");
    assert_eq!(
        r.status().as_u16(),
        404,
        "legacy /api/v1/__test/telegram/push must return 404"
    );
}
