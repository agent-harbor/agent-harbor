// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 verification tests for the Telegram-Chat initiative.
//!
//! Covers the webhook transport deliverables: the per-bot webhook
//! endpoint, the unguessable-URL behavior, the PATCH-driven transport
//! switch (long_poll ↔ webhook) calling `setWebhook` / `deleteWebhook`
//! on the appropriate `MockTelegramApiClient`, and the
//! defense-in-depth refusal to start a long_poll worker for a
//! production-tagged row without `AH_ALLOW_PROD_LONGPOLL=1`.

use ah_bot_manager::{
    BotSupervisor, BotWorkerFactory, ChannelChangeNotifier, ChannelStore, ChannelUpdate, Chat,
    CreateChannelParams, DEFAULT_BACKSTOP_INTERVAL, LocalBroadcast, Message, MockTelegramApiClient,
    SupervisorChannelRow, TelegramApiClient, Update, User, WebhookInboxRegistry,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext, TenantId};
use ah_rest_server::Server;
use ah_rest_server::bot_supervisor::{DispatcherBotFactory, StaticHandlerFactory};
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::ChannelRowApiClientResolver;
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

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

/// Per-row API resolver that always returns the same shared mock.
/// Used by tests where only one bot exists.
struct SingleMockResolver(Arc<MockTelegramApiClient>);
impl ChannelRowApiClientResolver for SingleMockResolver {
    fn resolve(&self, _row: &SupervisorChannelRow) -> Arc<dyn TelegramApiClient> {
        self.0.clone() as Arc<dyn TelegramApiClient>
    }
}

/// Bring up a fresh server with the M4 per-row API resolver wired so
/// the supervisor's per-bot worker AND the PATCH handler's setWebhook
/// call share the same mock client.  The handler factory is overridden
/// via `Server::with_chat_handler` so the dispatcher's replies are
/// deterministic.  Returns the bound URL and a snapshot of the state
/// fields the test needs to drive subsequent steps.
async fn bring_up_server(
    api_per_row: Arc<dyn ChannelRowApiClientResolver>,
    handler: Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
    public_base_url: Option<String>,
) -> (
    Arc<dyn ChannelStore>,
    Arc<WebhookInboxRegistry>,
    Arc<dyn ChannelChangeNotifier>,
    String,
    tokio::task::JoinHandle<()>,
) {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    config.public_base_url = public_base_url;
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

// ---------------------------------------------------------------------------
// webhook_endpoint_routes_to_dispatcher
// ---------------------------------------------------------------------------

/// POST a fake Telegram Update to the webhook URL → the per-bot
/// dispatcher persists the inbound message, the scripted handler
/// produces a reply, and the reply lands on the per-row mock's outbox.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_endpoint_routes_to_dispatcher() {
    let mock = Arc::new(MockTelegramApiClient::new());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(SingleMockResolver(mock.clone()));

    let (handler, _seen_rx) = ScriptedHandler::new(
        std::iter::repeat_with(|| Some(HandlerReply::text("webhook-dispatcher-saw-it"))).take(8),
    );
    let (store, webhook_inboxes, notifier, base_url, _serve) = bring_up_server(
        resolver,
        handler.clone() as Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
        Some("https://example.test".to_string()),
    )
    .await;

    let tenant = default_tenant();
    // Seed a row that starts life as webhook transport so the worker
    // boots directly into webhook mode (no setWebhook call needed for
    // this test — we're verifying the inbound pipeline).
    let row = store
        .create(&tenant, &telegram_params("100", "tok-wh"))
        .await
        .expect("create row");
    let row_id = row.record.id.clone();
    let secret = "deadbeefcafef00ddeadbeefcafef00d";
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

    // Publish a synthetic Inserted notifier event so the supervisor's
    // subscriber loop sees the row immediately rather than waiting on
    // the 30s backstop poller.
    let _ = notifier
        .publish(ah_bot_manager::ChannelChangeEvent::Inserted {
            channel_id: row_id.clone(),
            tenant_id: tenant.tenant_id().as_str().to_string(),
        })
        .await;

    // The server's own supervisor picks up the active row via the
    // backstop poller + initial scan.  Wait until the worker is up.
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
    let resp = client
        .post(format!("{base_url}/api/v1/chat/telegram/webhook/{secret}"))
        .json(&make_update(1, 100, 9001, "hello-via-webhook"))
        .send()
        .await
        .expect("post webhook");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "webhook POST must succeed with a valid secret"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !mock.outbox().is_empty() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("no outbound reply after webhook POST; outbox is empty");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let outbox = mock.outbox();
    assert_eq!(
        outbox[0].chat_id, "100",
        "reply must target the inbound chat_id (100)"
    );
    assert!(
        outbox[0].text.contains("webhook-dispatcher-saw-it"),
        "reply text must come from the scripted handler; got {:?}",
        outbox[0].text
    );
}

// ---------------------------------------------------------------------------
// webhook_secret_token_header_required
// ---------------------------------------------------------------------------

/// When a Telegram channel has a configured
/// `X-Telegram-Bot-Api-Secret-Token` (stored in `config`), the inbound
/// webhook handler MUST reject a delivery whose header is absent or
/// mismatched (401) and accept one that matches (200 + dispatched).
/// This is the real per-delivery authentication: the URL-path secret is
/// exposed by any TLS-terminating proxy or access log.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_secret_token_header_required() {
    use std::collections::HashMap;

    let mock = Arc::new(MockTelegramApiClient::new());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(SingleMockResolver(mock.clone()));

    let (handler, _seen_rx) = ScriptedHandler::new(
        std::iter::repeat_with(|| Some(HandlerReply::text("secret-token-ok"))).take(8),
    );
    let (store, webhook_inboxes, notifier, base_url, _serve) = bring_up_server(
        resolver,
        handler.clone() as Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
        Some("https://example.test".to_string()),
    )
    .await;

    let tenant = default_tenant();
    let row = store
        .create(&tenant, &telegram_params("100", "tok-wh-st"))
        .await
        .expect("create row");
    let row_id = row.record.id.clone();
    let secret = "feedfacefeedfacefeedfacefeedface";
    let secret_token = "tg-secret-token-abc123";
    let mut config_merge = HashMap::new();
    config_merge.insert(
        "telegram_secret_token".to_string(),
        secret_token.to_string(),
    );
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
                config_merge,
                ..Default::default()
            },
        )
        .await
        .expect("flip to webhook + set secret token");

    let _ = notifier
        .publish(ah_bot_manager::ChannelChangeEvent::Inserted {
            channel_id: row_id.clone(),
            tenant_id: tenant.tenant_id().as_str().to_string(),
        })
        .await;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if webhook_inboxes.channel_ids().await.iter().any(|id| id == &row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("webhook worker never registered inbox");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let client = reqwest::Client::new();
    let webhook_url = format!("{base_url}/api/v1/chat/telegram/webhook/{secret}");

    // (1) Absent header → 401, no dispatch.
    let resp = client
        .post(&webhook_url)
        .json(&make_update(1, 100, 9001, "no-header"))
        .send()
        .await
        .expect("post without header");
    assert_eq!(
        resp.status().as_u16(),
        401,
        "missing secret-token header must be rejected"
    );

    // (2) Wrong header → 401, no dispatch.
    let resp = client
        .post(&webhook_url)
        .header("X-Telegram-Bot-Api-Secret-Token", "wrong-token")
        .json(&make_update(2, 100, 9001, "wrong-header"))
        .send()
        .await
        .expect("post wrong header");
    assert_eq!(
        resp.status().as_u16(),
        401,
        "mismatched secret-token header must be rejected"
    );

    // Neither rejected delivery should have produced an outbound reply.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        mock.outbox().is_empty(),
        "rejected deliveries must not dispatch; outbox={:?}",
        mock.outbox()
    );

    // (3) Correct header → 200 + dispatched.
    let resp = client
        .post(&webhook_url)
        .header("X-Telegram-Bot-Api-Secret-Token", secret_token)
        .json(&make_update(3, 100, 9001, "good-header"))
        .send()
        .await
        .expect("post correct header");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "matching secret-token header must be accepted"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !mock.outbox().is_empty() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("no outbound reply after authenticated webhook POST");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        mock.outbox()[0].text.contains("secret-token-ok"),
        "authenticated delivery dispatched to the handler"
    );
}

// ---------------------------------------------------------------------------
// webhook_secret_unguessable_url
// ---------------------------------------------------------------------------

/// POSTing to /webhook/<wrong-secret> returns 404 with no leak about
/// which secrets exist; the response body is identical to what an
/// unmatched route returns.
#[tokio::test(flavor = "multi_thread")]
async fn webhook_secret_unguessable_url() {
    let mock = Arc::new(MockTelegramApiClient::new());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(SingleMockResolver(mock));
    // No supervisor handler needed for this test — we only POST.
    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let (store, _inboxes, _notifier, base_url, _serve) = bring_up_server(
        resolver,
        handler.clone() as Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
        Some("https://example.test".to_string()),
    )
    .await;

    let tenant = default_tenant();
    let row = store
        .create(&tenant, &telegram_params("200", "tok-wrong-secret"))
        .await
        .expect("create row");
    let known_secret = "knownsecretknownsecretknownsecre";
    store
        .update(
            &tenant,
            &row.record.id,
            &ChannelUpdate {
                transport: Some("webhook".to_string()),
                webhook_secret: Some(Some(known_secret.to_string())),
                webhook_url: Some(Some(format!(
                    "https://example.test/api/v1/chat/telegram/webhook/{known_secret}"
                ))),
                ..Default::default()
            },
        )
        .await
        .expect("flip to webhook");

    let client = reqwest::Client::new();
    let payload = serde_json::json!(make_update(1, 200, 9002, "should-not-route"));

    // (1) POST a payload to a wrong-secret webhook URL.
    let wrong_resp = client
        .post(format!(
            "{base_url}/api/v1/chat/telegram/webhook/wrongsecretwrongsecretwrongsecre"
        ))
        .json(&payload)
        .send()
        .await
        .expect("post wrong-secret");
    let wrong_status = wrong_resp.status().as_u16();
    let wrong_body = wrong_resp.text().await.expect("read body");

    // (2) POST a payload to a totally unregistered path.  This is the
    // axum-generated 404 baseline — the wrong-secret response body
    // must match it exactly so an attacker cannot distinguish "real
    // route, bad secret" from "no such route".
    let unknown_resp = client
        .post(format!(
            "{base_url}/api/v1/chat/telegram/webhook/this-is-not-32-hex-chars"
        ))
        .json(&payload)
        .send()
        .await
        .expect("post unknown");
    let unknown_status = unknown_resp.status().as_u16();
    let unknown_body = unknown_resp.text().await.expect("read body");

    assert_eq!(
        wrong_status, 404,
        "wrong-secret webhook POST must return 404"
    );
    assert_eq!(
        unknown_status, 404,
        "unmatched route POST must also return 404"
    );
    assert_eq!(
        wrong_body, unknown_body,
        "wrong-secret and unknown-path responses must be byte-identical (no info leak)"
    );
}

// ---------------------------------------------------------------------------
// switch_transport_long_poll_to_webhook
// ---------------------------------------------------------------------------

/// Start with `transport = long_poll`; PATCH `transport = webhook`;
/// assert setWebhook was called, the DB columns reflect the flip, and
/// the supervisor's running set still tracks the worker (now in
/// webhook mode).
#[tokio::test(flavor = "multi_thread")]
async fn switch_transport_long_poll_to_webhook() {
    let mock = Arc::new(MockTelegramApiClient::new());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(SingleMockResolver(mock.clone()));

    let (handler, _seen_rx) =
        ScriptedHandler::new(std::iter::repeat_with(|| Some(HandlerReply::text("flip"))).take(8));
    let (store, webhook_inboxes, notifier, base_url, _serve) = bring_up_server(
        resolver,
        handler.clone() as Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
        Some("https://example.test".to_string()),
    )
    .await;

    let tenant = default_tenant();
    // Seed a long_poll channel row.
    let row = store
        .create(&tenant, &telegram_params("300", "tok-flip"))
        .await
        .expect("create row");
    let row_id = row.record.id.clone();
    assert_eq!(row.record.transport, "long_poll");

    // Trigger the supervisor's subscriber loop to pick up the new row
    // immediately (no need to wait for the backstop poller's 30s tick).
    let _ = notifier
        .publish(ah_bot_manager::ChannelChangeEvent::Inserted {
            channel_id: row_id.clone(),
            tenant_id: tenant.tenant_id().as_str().to_string(),
        })
        .await;

    // Wait until the long_poll worker is up.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if webhook_inboxes.channel_ids().await.iter().any(|id| id == &row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("long_poll worker never registered inbox");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        mock.webhook_url().is_none(),
        "no setWebhook should have been called before the PATCH"
    );

    // PATCH /api/v1/manager/channels/{id} with transport=webhook.
    let client = reqwest::Client::new();
    let resp = client
        .patch(format!("{base_url}/api/v1/manager/channels/{row_id}"))
        .json(&serde_json::json!({
            "channel_type": "telegram",
            "config": {
                "transport": "webhook",
            },
        }))
        .send()
        .await
        .expect("patch");
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    assert_eq!(
        status, 200,
        "PATCH transport=webhook must succeed; body={body:?}"
    );

    // (a) setWebhook was called on the per-row mock with the expected URL.
    let webhook_url = mock.webhook_url().expect("setWebhook must have been called");
    assert!(
        webhook_url.starts_with("https://example.test/api/v1/chat/telegram/webhook/"),
        "webhook URL must use the configured public_base_url + canonical path; got {webhook_url}"
    );

    // (b) DB row carries the new transport/columns.
    let after = store.get(&tenant, &row_id).await.unwrap().unwrap();
    assert_eq!(after.record.transport, "webhook");
    let secret = after.record.webhook_secret.as_deref().expect("webhook_secret populated");
    assert!(secret.len() >= 16, "secret should be long: {secret}");
    assert_eq!(
        after.record.webhook_url.as_deref(),
        Some(webhook_url.as_str())
    );

    // (c) After the supervisor respawns the worker, the inbox should
    // still be registered (webhook mode) so any incoming webhook POST
    // would be deliverable.  We can't easily observe the polling task
    // stopping vs continuing in this test — but the webhook URL has
    // been set on the mock, and any further get_updates calls would
    // get queued, which we don't observe.  The strongest assertion
    // available without intrusive timing tricks is "webhook URL is set
    // on the mock AND the inbox is still registered".
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let ids = webhook_inboxes.channel_ids().await;
        if ids.contains(&row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "webhook worker did not register inbox after flip; inbox_ids={:?}",
                ids
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

// ---------------------------------------------------------------------------
// switch_transport_webhook_to_long_poll
// ---------------------------------------------------------------------------

/// Opposite direction.  Start with `transport = webhook`, PATCH
/// `transport = long_poll`.  Assert deleteWebhook was called, DB row
/// reflects the flip, and the worker remains registered in the inbox
/// (a long_poll worker still keeps an idle inbox alive — see
/// `bot_supervisor::run_bot_worker`).
#[tokio::test(flavor = "multi_thread")]
async fn switch_transport_webhook_to_long_poll() {
    let mock = Arc::new(MockTelegramApiClient::new());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(SingleMockResolver(mock.clone()));

    let (handler, _seen_rx) =
        ScriptedHandler::new(std::iter::repeat_with(|| Some(HandlerReply::text("flop"))).take(8));
    let (store, webhook_inboxes, notifier, base_url, _serve) = bring_up_server(
        resolver,
        handler.clone() as Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
        Some("https://example.test".to_string()),
    )
    .await;

    let tenant = default_tenant();
    let row = store
        .create(&tenant, &telegram_params("400", "tok-flop"))
        .await
        .expect("create row");
    let row_id = row.record.id.clone();
    let seed_secret = "seedsecretseedsecretseedsecretab";
    let seed_url = format!("https://example.test/api/v1/chat/telegram/webhook/{seed_secret}");
    store
        .update(
            &tenant,
            &row_id,
            &ChannelUpdate {
                transport: Some("webhook".to_string()),
                webhook_secret: Some(Some(seed_secret.to_string())),
                webhook_url: Some(Some(seed_url.clone())),
                ..Default::default()
            },
        )
        .await
        .expect("seed flip to webhook");
    // Pre-seed the mock so its `webhook_url()` reflects the seeded state.
    mock.set_webhook(&seed_url, None).await.expect("seed mock setWebhook");

    let _ = notifier
        .publish(ah_bot_manager::ChannelChangeEvent::Inserted {
            channel_id: row_id.clone(),
            tenant_id: tenant.tenant_id().as_str().to_string(),
        })
        .await;

    // Wait until the initial webhook worker is up.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if webhook_inboxes.channel_ids().await.iter().any(|id| id == &row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("initial webhook worker never started");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        mock.webhook_url().is_some(),
        "mock should still carry the seed webhook URL before the flip"
    );

    let client = reqwest::Client::new();
    let resp = client
        .patch(format!("{base_url}/api/v1/manager/channels/{row_id}"))
        .json(&serde_json::json!({
            "channel_type": "telegram",
            "config": {
                "transport": "long_poll",
            },
        }))
        .send()
        .await
        .expect("patch");
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    assert_eq!(status, 200, "PATCH must succeed; body={body:?}");

    // (a) deleteWebhook was called → mock's webhook_url is now None.
    assert!(
        mock.webhook_url().is_none(),
        "deleteWebhook should have cleared the mock's webhook URL"
    );

    // (b) DB row reflects the flip.
    let after = store.get(&tenant, &row_id).await.unwrap().unwrap();
    assert_eq!(after.record.transport, "long_poll");
    assert!(
        after.record.webhook_url.is_none(),
        "webhook_url must be NULLed after flip back to long_poll"
    );

    // (c) The worker is up again (long_poll mode).  We observe via
    // the inbox registration — both long_poll and webhook workers
    // register their inbox in our impl.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let ids = webhook_inboxes.channel_ids().await;
        if ids.contains(&row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "long_poll worker did not re-register inbox; inbox_ids={:?}",
                ids
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

// ---------------------------------------------------------------------------
// prod_token_refuses_longpoll_in_dev
// ---------------------------------------------------------------------------

/// Channels row with `production = true`, `transport = long_poll`, no
/// `AH_ALLOW_PROD_LONGPOLL` env var.  Spawn the worker via the
/// supervisor and assert the row's status flips to `errored` with a
/// `last_error` that references the long_poll / production constraint.
#[tokio::test(flavor = "multi_thread")]
async fn prod_token_refuses_longpoll_in_dev() {
    // Make sure the override is not set for this test.
    // SAFETY: this test runs in its own tokio runtime; the env var is
    // process-global and other tests in this binary do not set it.
    unsafe {
        std::env::remove_var("AH_ALLOW_PROD_LONGPOLL");
    }

    use ah_bot_manager::{DbChannelStore, TenantDataKeyManager, TokenCipher};
    use ah_local_db::Database;
    let db = Arc::new(Database::open_in_memory().await.expect("open db"));
    let cipher = Arc::new(TokenCipher::generate());
    let dek = Arc::new(TenantDataKeyManager::new(db.clone(), cipher));
    let store: Arc<dyn ChannelStore> = Arc::new(DbChannelStore::new(db.clone(), dek));
    let tenant_a =
        TenantContext::new(TenantId::new("55555555-5555-5555-5555-555555555555").expect("uuid"));

    let row = store
        .create(
            &tenant_a,
            &CreateChannelParams {
                channel_type: "telegram".to_string(),
                chat_id: Some("500".to_string()),
                token: Some("tok-prod".to_string()),
                production: true,
                ..Default::default()
            },
        )
        .await
        .expect("create row");
    let row_id = row.record.id.clone();
    assert!(row.record.production);
    assert_eq!(row.record.transport, "long_poll");

    let mock = Arc::new(MockTelegramApiClient::new());
    let mock_for_supervisor = mock.clone();
    let row_id_for_supervisor = row_id.clone();
    let supervisor_per_row: ah_rest_server::bot_supervisor::PerRowTelegramApiFactory = Arc::new(
        move |row: &SupervisorChannelRow| -> Arc<dyn TelegramApiClient> {
            assert_eq!(row.id, row_id_for_supervisor);
            mock_for_supervisor.clone() as Arc<dyn TelegramApiClient>
        },
    );

    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let factory = DispatcherBotFactory {
        db: db.clone(),
        store: store.clone(),
        platform_hooks: None,
        handler_factory: Arc::new(StaticHandlerFactory(handler)),
        telegram_api_override: None,
        telegram_api_per_row: Some(supervisor_per_row),
        workspace_root: std::env::temp_dir(),
        webhook_inboxes: Arc::new(WebhookInboxRegistry::new()),
    };
    let notifier = Arc::new(LocalBroadcast::new());
    let supervisor = BotSupervisor::start(
        store.clone(),
        notifier.clone() as Arc<dyn ChannelChangeNotifier>,
        Arc::new(factory) as Arc<dyn BotWorkerFactory>,
        DEFAULT_BACKSTOP_INTERVAL,
    )
    .await
    .expect("supervisor");

    // Wait until the row's status flips to `errored` with a reason
    // that mentions long_poll or production.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let r = store.get(&tenant_a, &row_id).await.unwrap().unwrap();
        if r.record.status == "errored" {
            let reason = r
                .record
                .last_error
                .as_deref()
                .expect("last_error must be populated when refusing long_poll");
            let reason_lc = reason.to_lowercase();
            assert!(
                reason_lc.contains("long_poll") || reason_lc.contains("production"),
                "last_error must reference long_poll or production; got {reason:?}"
            );
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "row status never flipped to `errored`; got status={:?} last_error={:?}",
                r.record.status, r.record.last_error
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // The mock must not have been polled — the worker bailed out
    // before the polling loop started.  The `MockTelegramApiClient`
    // doesn't track get_updates calls explicitly, but we can assert
    // no outbound messages were sent (the only way they'd appear is
    // if the dispatcher had been engaged, which requires a successful
    // get_updates call).
    assert!(
        mock.outbox().is_empty(),
        "no outbound messages should have been sent; got {:?}",
        mock.outbox()
    );

    // Publish StatusChanged so the supervisor drops the AbortHandle.
    notifier
        .publish(ah_bot_manager::ChannelChangeEvent::StatusChanged {
            channel_id: row_id.clone(),
            new_status: "errored".to_string(),
        })
        .await
        .expect("publish");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if !supervisor.running_bot_ids().await.contains(&row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "supervisor still tracks row {row_id} after refusal; running={:?}",
                supervisor.running_bot_ids().await
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
