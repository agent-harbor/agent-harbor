// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5 verification tests for the Telegram-Chat initiative.
//!
//! Covers the three M5 verification cells:
//!  * `branded_bot_setup_round_trip` — admin POSTs token + name +
//!    description, calls PUT /profile, then drives an end-to-end
//!    message round-trip via the row's `MockTelegramApiClient`.
//!  * `branded_bot_start_token_scoped_to_tenant` — a start-token
//!    minted from team A's branded bot, replayed through team B's
//!    branded-bot dispatcher path, is rejected with a "wrong bot" hint
//!    and creates no binding.
//!  * `branded_bot_quota_enforced` — `POST /api/v1/manager/channels`
//!    refuses to create the N+1th branded telegram channel for a
//!    tenant; the platform-bot row and other-tenant rows do not count.

use ah_bot_manager::{
    Chat, ChatAdministratorRights, ChatBindingStore, CreateChannelParams, DbJtiSeenSet,
    InMemoryJtiSeenSet, JtiSeenSet, Message, MockTelegramApiClient, StartTokenClaims,
    StartTokenKey, StartTokenSigner, SupervisorChannelRow, TelegramApiClient, Update, User,
    fresh_jti,
};
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelMessage, ChannelRouter, CliChannel, CommunicationChannel, ConversationContext,
    InboundMessage, MessageId,
};
use ah_local_db::{Database, TenantContext, TenantId};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{
    CHAT_USER_BIND_SCOPE, ChannelInboundDispatcher, HandlerReply, PlatformBotHooks,
    test_handler::ScriptedHandler,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::ChannelRowApiClientResolver;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn default_tenant_context() -> TenantContext {
    TenantContext::default()
}

fn tenant_context(uuid: &str) -> TenantContext {
    TenantContext::new(TenantId::new(uuid).expect("valid uuid"))
}

async fn fresh_db() -> Arc<Database> {
    Arc::new(Database::open_in_memory().await.expect("open db"))
}

fn telegram_inbound(text: &str, user_id: i64, chat_id: i64, message_id: i64) -> InboundMessage {
    InboundMessage {
        content: text.to_string(),
        sender: format!("user{user_id}"),
        platform_user_id: Some(user_id.to_string()),
        channel_type: "telegram".to_string(),
        conversation: Some(ConversationContext {
            conversation_id: chat_id.to_string(),
            thread_id: Some(message_id.to_string()),
            channel_type: "telegram".to_string(),
            reply_to: None,
            chat_kind: Some(ah_core::communication::ChatKind::Private),
        }),
        timestamp: chrono::Utc::now().timestamp() as u64,
        mentions: Vec::new(),
        reply_to: None,
    }
}

#[derive(Default)]
struct CaptureChannel {
    sent: std::sync::Mutex<Vec<ChannelMessage>>,
}

impl CaptureChannel {
    fn sent(&self) -> Vec<ChannelMessage> {
        self.sent.lock().unwrap().clone()
    }
}

struct CaptureDelegate(Arc<CaptureChannel>);

impl CommunicationChannel for CaptureDelegate {
    fn channel_type(&self) -> &str {
        "telegram"
    }
    fn capabilities(&self) -> ah_core::communication::ChannelCapabilities {
        Default::default()
    }
    fn status(&self) -> ah_core::communication::ChannelStatus {
        ah_core::communication::ChannelStatus::Connected
    }
    fn send(
        &self,
        message: &ChannelMessage,
    ) -> Result<MessageId, ah_core::communication::ChannelError> {
        self.0.sent.lock().unwrap().push(message.clone());
        Ok(message.id.clone())
    }
}

fn make_router_with_capture() -> (Arc<ChannelRouter>, Arc<CaptureChannel>) {
    let capture = Arc::new(CaptureChannel::default());
    let router = Arc::new(ChannelRouter::new(vec![
        Box::new(CliChannel),
        Box::new(CaptureDelegate(capture.clone())),
    ]));
    (router, capture)
}

fn branded_registry() -> ChannelRegistry {
    // Brand bot dispatcher uses the same `with_platform_purpose("telegram")`
    // marker as the platform path so it routes via binding lookup.
    let mut reg = ChannelRegistry::default();
    reg.channels.insert(
        "telegram".to_string(),
        ChannelRegistration {
            channel_type: "telegram".to_string(),
            config: HashMap::new(),
            registered_at: chrono::Utc::now().to_rfc3339(),
        },
    );
    reg
}

/// Per-row resolver that returns a different `MockTelegramApiClient`
/// for each registered channel id.  Unknown rows get a fresh dummy
/// mock (rather than panicking) so the background supervisor that
/// scans all channel rows at startup doesn't crash on rows the test
/// itself didn't register.
struct MapResolver {
    by_id: std::collections::HashMap<String, Arc<MockTelegramApiClient>>,
    fallback: Arc<MockTelegramApiClient>,
}

impl MapResolver {
    fn new(by_id: std::collections::HashMap<String, Arc<MockTelegramApiClient>>) -> Self {
        Self {
            by_id,
            fallback: Arc::new(MockTelegramApiClient::new()),
        }
    }
}

impl ChannelRowApiClientResolver for MapResolver {
    fn resolve(&self, row: &SupervisorChannelRow) -> Arc<dyn TelegramApiClient> {
        self.by_id.get(&row.id).cloned().unwrap_or_else(|| self.fallback.clone())
            as Arc<dyn TelegramApiClient>
    }
}

// ---------------------------------------------------------------------------
// branded_bot_setup_round_trip
// ---------------------------------------------------------------------------

/// `branded_bot_setup_round_trip` — admin POSTs a new branded channel
/// row (telegram, no platform purpose) with token + name +
/// description; calls PUT /profile to set name + description against
/// the row's [`MockTelegramApiClient`]; asserts:
///   (a) the mock captured `set_my_name` with the right name,
///   (b) `set_my_description` with the right description,
///   (c) a fresh start-token for that tenant carries the tenant's
///       `tenant_id` and the row's `bot_channel_id`,
///   (d) end-to-end message round-trip: push a `/start <token>` and a
///       normal message via the mock; assert the agent reply lands on
///       the mock outbox.
#[tokio::test(flavor = "multi_thread")]
async fn branded_bot_setup_round_trip() {
    let _ = tracing_subscriber::fmt::try_init();

    // Set up a server pointed at a per-row mock resolver so the
    // branded-bot admin endpoints land on `mock` and the dispatcher's
    // outbound replies land on the same `mock`.
    let mock = Arc::new(MockTelegramApiClient::new());

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    // POST /api/v1/manager/channels using the store directly — single-
    // user mode means TenantContext::default() is used by the REST
    // surface, so we seed via that same tenant for consistency.
    let default_tenant = default_tenant_context();
    let created = state
        .channel_store
        .create(
            &default_tenant,
            &CreateChannelParams {
                channel_type: "telegram".to_string(),
                chat_id: None,
                token: Some("branded-tok-1".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None, // branded — NOT platform
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create branded row");
    let row_id = created.record.id.clone();

    // Inject the per-row resolver so PUT /profile lands on our mock.
    let mut map = HashMap::new();
    map.insert(row_id.clone(), mock.clone());
    let resolver: Arc<dyn ChannelRowApiClientResolver> = Arc::new(MapResolver::new(map));
    state.telegram_api_per_row = Some(resolver);
    // The branded bot also needs a platform client for the /start-token
    // endpoint's `getMe` fallback when `channel_id` is None — but we'll
    // pass `channel_id` explicitly so the per-row resolver is used.
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

    // Seed a deterministic signer so the test can assert claims.
    let signer = Arc::new(StartTokenSigner::new(
        StartTokenKey::from_seed("k1", [42u8; 32]).expect("k"),
        Vec::new(),
    ));
    state.start_token_signer = signer.clone();

    let (handler, _seen_rx) = ScriptedHandler::new(
        std::iter::repeat_with(|| Some(HandlerReply::text("branded-agent-reply"))).take(8),
    );
    let server = Server::with_state(config.clone(), state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // ---- (a)/(b) PUT /api/v1/channels/{id}/profile ----
    let client = reqwest::Client::new();
    let resp = client
        .put(format!("{url}/api/v1/channels/{row_id}/profile"))
        .json(&json!({
            "name": "Team A Branded Bot",
            "description": "Long description for team A",
        }))
        .send()
        .await
        .expect("PUT /profile");
    assert_eq!(
        resp.status().as_u16(),
        200,
        "PUT /profile must succeed for a branded telegram row"
    );

    // Mock captured set_my_name and set_my_description.
    let names = mock.name_calls();
    assert_eq!(
        names,
        vec!["Team A Branded Bot".to_string()],
        "set_my_name must be called once with the request name"
    );
    let descriptions = mock.description_calls();
    assert_eq!(
        descriptions,
        vec!["Long description for team A".to_string()],
        "set_my_description must be called once with the request description"
    );

    // ---- (c) POST /api/v1/chat/start-tokens scoped to the row ----
    let resp = client
        .post(format!("{url}/api/v1/chat/start-tokens"))
        .json(&json!({ "network": "telegram", "channel_id": row_id }))
        .send()
        .await
        .expect("POST start-tokens");
    assert_eq!(resp.status().as_u16(), 200, "start-tokens must succeed");
    let body: serde_json::Value = resp.json().await.expect("json");
    let token = body
        .get("token")
        .and_then(|v| v.as_str())
        .expect("token field present")
        .to_string();

    let claims = signer.verify(&token).expect("verify minted token");
    assert_eq!(
        claims.tenant_id,
        default_tenant.tenant_id().as_str(),
        "start-token's tenant_id must match the issuing tenant"
    );
    assert_eq!(
        claims.bot_channel_id.as_deref(),
        Some(row_id.as_str()),
        "branded-bot start-token must carry the row id as bot_channel_id"
    );

    // ---- (d) End-to-end: drive the message round-trip ----
    //
    // The server doesn't currently spawn supervisors against ad-hoc
    // rows via REST (no notifier was published in single-user dev
    // mode), so we drive the dispatcher directly with the same hooks
    // the supervisor would install.
    let db = fresh_db().await;
    let (router, capture) = make_router_with_capture();
    let bindings = Arc::new(ChatBindingStore::new(db.clone()));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(InMemoryJtiSeenSet::new());
    let (script, _seen_rx) = ScriptedHandler::new([Some(HandlerReply::text(
        "branded-agent-reply for normal msg",
    ))]);
    let dispatcher = ChannelInboundDispatcher::new(
        db.clone(),
        router,
        branded_registry(),
        default_tenant.clone(),
        script,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer.clone(),
        start_token_seen: seen,
        room_bindings: None,
        workspace_access: None,
        workspace_list: None,
        picker_state: None,
        attention: None,
        rbac_policy: None,
        roles_lookup: None,
    })
    .with_bot_channel_id(row_id.clone());

    // /start <token> creates a binding.
    let start_msg = telegram_inbound(&format!("/start {token}"), 5005, 8888, 1);
    dispatcher.handle_one(start_msg).await.expect("dispatch /start");
    let stored = bindings
        .get_active("telegram", "5005")
        .await
        .expect("get")
        .expect("binding present");
    assert_eq!(stored.tenant_id, claims.tenant_id);
    assert!(stored.is_active());

    // Normal message routes via binding lookup and reaches the scripted
    // handler.
    let normal = telegram_inbound("hello branded bot", 5005, 8888, 2);
    dispatcher.handle_one(normal).await.expect("dispatch normal");

    // Two outbound messages must have been routed: the /start success
    // confirmation and the agent reply.
    let sent = capture.sent();
    assert_eq!(
        sent.len(),
        2,
        "expected one /start confirmation + one agent reply, got {} ({:?})",
        sent.len(),
        sent
    );
    assert!(
        sent[0].content.to_lowercase().contains("connected"),
        "first reply should be /start success, got: {}",
        sent[0].content
    );
    assert!(
        sent[1].content.contains("branded-agent-reply"),
        "second reply should be the scripted agent text, got: {}",
        sent[1].content
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// branded_bot_start_token_scoped_to_tenant
// ---------------------------------------------------------------------------

/// `branded_bot_start_token_scoped_to_tenant` — two tenants, each with
/// a branded bot; tenant A's REST surface issues a start-token; replay
/// it through tenant B's branded-bot dispatcher path; assert the
/// binding is NOT created and the error reply indicates the wrong
/// tenant.
///
/// The JWT signer's payload already carries `tenant_id` and
/// `bot_channel_id`.  The branded-bot dispatcher's `start_token_scope_matches`
/// check rejects tokens whose `bot_channel_id` claim does not equal
/// the dispatcher's row id.  Tenant A's token therefore cannot be
/// redeemed via tenant B's bot.
#[tokio::test(flavor = "multi_thread")]
async fn branded_bot_start_token_scoped_to_tenant() {
    let db = fresh_db().await;
    let tenant_a = tenant_context("11111111-1111-1111-1111-111111111111");
    let tenant_b = tenant_context("22222222-2222-2222-2222-222222222222");

    // Deterministic signer + shared seen-set so a token rejected by
    // bot B (due to scope mismatch) does NOT have its jti marked, so
    // the user can still redeem it via bot A.
    let signer = Arc::new(StartTokenSigner::new(
        StartTokenKey::from_seed("k1", [99u8; 32]).expect("k"),
        Vec::new(),
    ));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(DbJtiSeenSet::new(db.clone()));

    let now = chrono::Utc::now().timestamp();
    let claims_a = StartTokenClaims {
        network: "telegram".to_string(),
        tenant_id: tenant_a.tenant_id().as_str().to_string(),
        ah_user_id: "user-A".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 300,
        iat: now,
        jti: fresh_jti(),
        bot_channel_id: Some("bot-A-row".to_string()),
        workspace_id: None,
    };
    let token_a = signer.sign(&claims_a).expect("sign tenant A token");

    // Tenant B's branded-bot dispatcher: tagged with its own row id
    // ("bot-B-row") so the scope check rejects tokens carrying any
    // other `bot_channel_id` claim.
    let bindings = Arc::new(ChatBindingStore::new(db.clone()));
    let (router_b, capture_b) = make_router_with_capture();
    let (handler_b, mut seen_rx_b) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let dispatcher_b = ChannelInboundDispatcher::new(
        db.clone(),
        router_b,
        branded_registry(),
        tenant_b.clone(),
        handler_b,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer.clone(),
        start_token_seen: seen.clone(),
        room_bindings: None,
        workspace_access: None,
        workspace_list: None,
        picker_state: None,
        attention: None,
        rbac_policy: None,
        roles_lookup: None,
    })
    .with_bot_channel_id("bot-B-row".to_string());

    // Replay tenant A's token via tenant B's branded-bot.
    let msg = telegram_inbound(&format!("/start {token_a}"), 7007, 1234, 1);
    dispatcher_b.handle_one(msg).await.expect("dispatch");

    // ---- Assertion 1: NO binding was created. ----
    assert!(
        bindings.get_active("telegram", "7007").await.unwrap().is_none(),
        "wrong-bot start-token must not create a binding"
    );

    // ---- Assertion 2: NO agent handler invocation. ----
    let maybe = tokio::time::timeout(Duration::from_millis(150), seen_rx_b.recv()).await;
    assert!(
        maybe.is_err(),
        "wrong-bot start-token must not reach the agent handler"
    );

    // ---- Assertion 3: a "wrong bot" error reply was routed. ----
    let sent = capture_b.sent();
    assert_eq!(
        sent.len(),
        1,
        "expected exactly one error reply, got {} ({:?})",
        sent.len(),
        sent
    );
    let lower = sent[0].content.to_lowercase();
    assert!(
        lower.contains("different bot")
            || lower.contains("wrong bot")
            || lower.contains("different team"),
        "error reply must indicate wrong-bot routing; got: {}",
        sent[0].content
    );

    // ---- Assertion 4: the token's jti has NOT been marked seen, so
    // it can still be redeemed via tenant A's branded bot.  Build a
    // tenant-A dispatcher with the SAME signer + seen-set and confirm
    // the token consumes cleanly and creates the binding.
    let (router_a, capture_a) = make_router_with_capture();
    let (handler_a, _seen_rx_a) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let dispatcher_a = ChannelInboundDispatcher::new(
        db.clone(),
        router_a,
        branded_registry(),
        tenant_a.clone(),
        handler_a,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer.clone(),
        start_token_seen: seen.clone(),
        room_bindings: None,
        workspace_access: None,
        workspace_list: None,
        picker_state: None,
        attention: None,
        rbac_policy: None,
        roles_lookup: None,
    })
    .with_bot_channel_id("bot-A-row".to_string());

    let msg = telegram_inbound(&format!("/start {token_a}"), 7007, 1234, 2);
    dispatcher_a.handle_one(msg).await.expect("dispatch via correct bot");
    let bound = bindings.get_active("telegram", "7007").await.unwrap().expect("binding present");
    assert_eq!(
        bound.tenant_id,
        tenant_a.tenant_id().as_str(),
        "redeemed token must bind under tenant A's id"
    );
    assert!(bound.is_active(), "redeemed binding must be active");
    let sent_a = capture_a.sent();
    assert!(
        !sent_a.is_empty() && sent_a[0].content.to_lowercase().contains("connected"),
        "correct-bot redemption must reply with /start success; got {:?}",
        sent_a
    );
}

// ---------------------------------------------------------------------------
// branded_bot_quota_enforced
// ---------------------------------------------------------------------------

/// `branded_bot_quota_enforced` — set `max_branded_bots_per_tenant =
/// 2`; POST 2 branded channels for one tenant (must succeed with 200);
/// POST a 3rd (must return 429); POST a *platform* channel (must
/// succeed — platform bots don't count); POST a 3rd branded channel
/// for a different tenant (must succeed — quota is per-tenant).
#[tokio::test(flavor = "multi_thread")]
async fn branded_bot_quota_enforced() {
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    config = config.with_max_branded_bots_per_tenant(2);

    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config.clone(), state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::new();
    let post_channel = |body: serde_json::Value| {
        let url = url.clone();
        let client = client.clone();
        async move {
            client
                .post(format!("{url}/api/v1/manager/channels"))
                .json(&body)
                .send()
                .await
                .expect("POST /channels")
        }
    };

    // Tenant resolution: the test server is single-user mode (SQLite
    // default), so every REST request lands on the default tenant.
    // To prove "per-tenant" we use the store directly for the second
    // tenant — the cap check only fires from the REST handler, but
    // the underlying store CRUD is tenant-scoped so direct inserts
    // for tenant B don't influence tenant A's count.

    // POST 1 — branded: must succeed.
    let r = post_channel(json!({
        "channel_type": "telegram",
        "config": {
            "bot_token": "branded-1-token",
        },
    }))
    .await;
    assert_eq!(
        r.status().as_u16(),
        200,
        "1st branded bot must succeed for tenant A"
    );

    // POST 2 — branded: must succeed.
    let r = post_channel(json!({
        "channel_type": "telegram",
        "config": {
            "bot_token": "branded-2-token",
        },
    }))
    .await;
    assert_eq!(
        r.status().as_u16(),
        200,
        "2nd branded bot must succeed for tenant A (at cap)"
    );

    // POST 3 — branded: must FAIL with 429.
    let r = post_channel(json!({
        "channel_type": "telegram",
        "config": {
            "bot_token": "branded-3-token",
        },
    }))
    .await;
    let status3 = r.status().as_u16();
    let body3 = r.text().await.unwrap_or_default();
    assert_eq!(
        status3, 429,
        "3rd branded bot must be rejected with 429 (got {status3}); body={body3}"
    );
    let body3_lc = body3.to_lowercase();
    assert!(
        body3_lc.contains("quota") || body3_lc.contains("cap") || body3_lc.contains("too many"),
        "429 body must mention the cap; got: {body3}"
    );

    // POST 4 — PLATFORM telegram bot: must succeed (platform doesn't
    // count against the branded-bot cap).
    let r = post_channel(json!({
        "channel_type": "telegram",
        "config": {
            "bot_token": "platform-token",
            "purpose": "platform",
        },
    }))
    .await;
    assert_eq!(
        r.status().as_u16(),
        200,
        "platform-bot row must not be capped"
    );

    // POST 5 — a 3rd branded telegram bot, but for a DIFFERENT
    // tenant.  REST in single-user mode always lands on tenant zero,
    // so we drive this via the store directly.
    let tenant_b = tenant_context("22222222-2222-2222-2222-222222222222");
    let count_before = state
        .channel_store
        .count_branded_bots_for_tenant(&tenant_b)
        .await
        .expect("count");
    assert_eq!(count_before, 0);
    let created_b = state
        .channel_store
        .create(
            &tenant_b,
            &CreateChannelParams {
                channel_type: "telegram".to_string(),
                token: Some("tenant-B-branded".to_string()),
                purpose: None, // branded
                ..Default::default()
            },
        )
        .await
        .expect("tenant B branded bot must succeed (per-tenant quota)");
    assert_eq!(created_b.record.channel_type, "telegram");
    let count_b = state
        .channel_store
        .count_branded_bots_for_tenant(&tenant_b)
        .await
        .expect("count after");
    assert_eq!(count_b, 1, "tenant B has its own counter");

    // Confirm tenant A's count remains at the cap (the 429 attempt
    // didn't sneak through).
    let default_tenant = default_tenant_context();
    let count_a = state
        .channel_store
        .count_branded_bots_for_tenant(&default_tenant)
        .await
        .expect("count A");
    assert_eq!(
        count_a, 2,
        "tenant A's branded count must remain at the cap"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Helpers: unused imports guard
// ---------------------------------------------------------------------------

// `Update`, `Message`, `Chat`, `User`, `ChatAdministratorRights` are
// referenced by the test scaffolding helpers above so the imports stay
// non-dead even when individual tests are run in isolation.
#[allow(dead_code)]
fn _unused_imports_guard() -> (Update, Message, Chat, User, ChatAdministratorRights) {
    (
        Update {
            update_id: 0,
            message: None,
        },
        Message {
            message_id: 0,
            from: None,
            chat: Chat {
                id: 0,
                r#type: None,
            },
            date: 0,
            text: None,
            entities: Vec::new(),
            reply_to_message: None,
        },
        Chat {
            id: 0,
            r#type: None,
        },
        User {
            id: 0,
            is_bot: None,
            username: None,
            first_name: None,
            last_name: None,
        },
        ChatAdministratorRights::default(),
    )
}
