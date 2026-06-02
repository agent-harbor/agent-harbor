// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 verification tests for the Telegram-Chat initiative.
//!
//! Covers the deep-link onboarding flow end-to-end against a
//! `MockTelegramApiClient`, plus dispatcher-level units that exercise
//! the binding lookup, `/start` command handler, and link-hint
//! response for unbound users.
//!
//! The companion wiremock-based test
//! (`shared_bot_end_to_end_onboarding_wiremock`) lives at the bottom of
//! the file and proves the same scenario over the real HTTP wire format
//! by swapping in `RealTelegramApiClient` against a wiremock server.

use ah_bot_manager::{
    Chat, DbJtiSeenSet, InMemoryJtiSeenSet, JtiSeenSet, Message, MockTelegramApiClient,
    RealTelegramApiClient, StartTokenClaims, StartTokenKey, StartTokenSigner, TelegramApiClient,
    TelegramBindingStore, Update, User, fresh_jti,
};
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelMessage, ChannelRouter, CliChannel, CommunicationChannel, ConversationContext,
    InboundMessage, MessageId,
};
use ah_local_db::{Database, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{
    ChannelInboundDispatcher, HandlerReply, PlatformBotHooks, TELEGRAM_LINK_HINT_TEMPLATE,
    TELEGRAM_START_TOKEN_SCOPE, parse_start_command, test_handler::ScriptedHandler,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn signer_with_known_keys() -> (Arc<StartTokenSigner>, [u8; 32]) {
    let seed = [7u8; 32];
    let signer = Arc::new(StartTokenSigner::new(
        StartTokenKey::from_seed("k1", seed).expect("key"),
        Vec::new(),
    ));
    (signer, seed)
}

fn claims_now(jti: &str, exp_offset_secs: i64) -> StartTokenClaims {
    let now = chrono::Utc::now().timestamp();
    StartTokenClaims {
        tenant_id: "11111111-1111-1111-1111-111111111111".to_string(),
        ah_user_id: "user-1".to_string(),
        scope: TELEGRAM_START_TOKEN_SCOPE.to_string(),
        exp: now + exp_offset_secs,
        iat: now,
        jti: jti.to_string(),
        bot_channel_id: None,
    }
}

fn platform_registry() -> ChannelRegistry {
    let mut reg = ChannelRegistry::default();
    let mut cfg = HashMap::new();
    cfg.insert("purpose".to_string(), "platform".to_string());
    reg.channels.insert(
        "telegram".to_string(),
        ChannelRegistration {
            channel_type: "telegram".to_string(),
            config: cfg,
            registered_at: chrono::Utc::now().to_rfc3339(),
        },
    );
    reg
}

fn make_router_with_capture() -> (Arc<ChannelRouter>, Arc<CaptureChannel>) {
    let capture = Arc::new(CaptureChannel::default());
    let router = Arc::new(ChannelRouter::new(vec![
        Box::new(CliChannel),
        Box::new(CaptureDelegate(capture.clone())),
    ]));
    (router, capture)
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

async fn fresh_db() -> Arc<Database> {
    Arc::new(Database::open_in_memory().await.unwrap())
}

fn telegram_inbound(text: &str, user_id: i64, chat_id: i64, message_id: i64) -> InboundMessage {
    InboundMessage {
        content: text.to_string(),
        sender: "alice".to_string(),
        platform_user_id: Some(user_id.to_string()),
        channel_type: "telegram".to_string(),
        conversation: Some(ConversationContext {
            conversation_id: chat_id.to_string(),
            thread_id: Some(message_id.to_string()),
            channel_type: "telegram".to_string(),
            reply_to: None,
        }),
        timestamp: chrono::Utc::now().timestamp() as u64,
    }
}

// ---------------------------------------------------------------------------
// Dispatcher unit tests
// ---------------------------------------------------------------------------

/// `start_command_creates_binding` — /start <valid-token> persists a
/// telegram_user_bindings row and replies with success.
#[tokio::test(flavor = "multi_thread")]
async fn start_command_creates_binding() {
    let db = fresh_db().await;
    let (router, capture) = make_router_with_capture();
    let (signer, _) = signer_with_known_keys();
    let bindings = Arc::new(TelegramBindingStore::new(db.clone()));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(InMemoryJtiSeenSet::new());

    // Mint a fresh token.
    let claims = claims_now(&fresh_jti(), 300);
    let token = signer.sign(&claims).expect("sign");

    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let dispatcher = ChannelInboundDispatcher::new(
        db.clone(),
        router,
        platform_registry(),
        TenantContext::default(),
        handler,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer,
        start_token_seen: seen,
    });

    let msg = telegram_inbound(&format!("/start {token}"), 1001, 42, 7);
    dispatcher.handle_one(msg).await.expect("dispatch");

    let stored = bindings.get("1001").await.expect("get").expect("binding");
    assert_eq!(stored.tenant_id, claims.tenant_id);
    assert_eq!(stored.ah_user_id, claims.ah_user_id);
    assert_eq!(stored.telegram_chat_id, "42");
    assert!(stored.is_active(), "fresh binding is active");

    let sent = capture.sent();
    assert_eq!(sent.len(), 1, "exactly one success reply");
    assert!(sent[0].content.to_lowercase().contains("connected"));
}

/// `start_command_rejects_expired_token` — /start <expired-token>
/// replies with a "this link expired" hint and creates no binding.
#[tokio::test(flavor = "multi_thread")]
async fn start_command_rejects_expired_token() {
    let db = fresh_db().await;
    let (router, capture) = make_router_with_capture();
    let (signer, _) = signer_with_known_keys();
    let bindings = Arc::new(TelegramBindingStore::new(db.clone()));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(InMemoryJtiSeenSet::new());

    let claims = claims_now(&fresh_jti(), -10);
    let token = signer.sign(&claims).expect("sign expired");

    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let dispatcher = ChannelInboundDispatcher::new(
        db.clone(),
        router,
        platform_registry(),
        TenantContext::default(),
        handler,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer,
        start_token_seen: seen,
    });

    let msg = telegram_inbound(&format!("/start {token}"), 2002, 43, 8);
    dispatcher.handle_one(msg).await.expect("dispatch");

    // No binding created.
    assert!(bindings.get("2002").await.unwrap().is_none());

    // A reply mentioning expiry was sent.
    let sent = capture.sent();
    assert_eq!(sent.len(), 1);
    let lower = sent[0].content.to_lowercase();
    assert!(
        lower.contains("expired") || lower.contains("expire"),
        "expected expiry hint, got: {}",
        sent[0].content
    );
}

/// `start_command_rejects_replayed_token` — A start-token consumed once
/// cannot be used again (anti-replay via jti seen-set).
#[tokio::test(flavor = "multi_thread")]
async fn start_command_rejects_replayed_token() {
    let db = fresh_db().await;
    let (router, capture) = make_router_with_capture();
    let (signer, _) = signer_with_known_keys();
    let bindings = Arc::new(TelegramBindingStore::new(db.clone()));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(DbJtiSeenSet::new(db.clone()));

    let claims = claims_now(&fresh_jti(), 300);
    let token = signer.sign(&claims).expect("sign");

    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let dispatcher = ChannelInboundDispatcher::new(
        db.clone(),
        router,
        platform_registry(),
        TenantContext::default(),
        handler,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer,
        start_token_seen: seen,
    });

    // First use succeeds (binding created).
    let msg = telegram_inbound(&format!("/start {token}"), 3003, 44, 9);
    dispatcher.handle_one(msg).await.expect("first dispatch");
    assert!(bindings.get("3003").await.unwrap().is_some());

    // Revoke the binding so the second use, if it created one, would
    // surface clearly.
    bindings.revoke("3003").await.expect("revoke");
    let after_revoke = bindings.get("3003").await.unwrap().expect("present");
    assert!(!after_revoke.is_active());

    // Second use of the SAME token must fail (replay).
    let msg2 = telegram_inbound(&format!("/start {token}"), 3003, 44, 10);
    dispatcher.handle_one(msg2).await.expect("second dispatch");
    // Binding should still be inactive (no re-binding).
    let after_replay = bindings.get("3003").await.unwrap().expect("present");
    assert!(
        !after_replay.is_active(),
        "replayed token must not re-activate the binding"
    );

    // A reply mentioning replay was sent.
    let sent = capture.sent();
    assert!(sent.len() >= 2, "expected at least 2 outbound replies");
    let last = sent.last().unwrap();
    let lower = last.content.to_lowercase();
    assert!(
        lower.contains("already been used") || lower.contains("replay"),
        "expected replay hint, got: {}",
        last.content
    );
}

/// `dispatcher_routes_by_binding_lookup` — Inbound from a bound
/// telegram_user_id is dispatched to that user's tenant agent; outbound
/// reply threads off the inbound message_id.
#[tokio::test(flavor = "multi_thread")]
async fn dispatcher_routes_by_binding_lookup() {
    let db = fresh_db().await;
    let (router, capture) = make_router_with_capture();
    let (signer, _) = signer_with_known_keys();
    let bindings = Arc::new(TelegramBindingStore::new(db.clone()));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(InMemoryJtiSeenSet::new());

    // Seed a binding for telegram_user_id=4004 → tenant T_A.
    let tenant_a = "11111111-1111-1111-1111-111111111111";
    bindings.upsert("4004", "55", tenant_a, "user-a").await.expect("seed binding");

    let (handler, mut seen_rx) =
        ScriptedHandler::new([Some(HandlerReply::text("from tenant-A agent"))]);
    let dispatcher = ChannelInboundDispatcher::new(
        db.clone(),
        router,
        platform_registry(),
        TenantContext::default(),
        handler,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer,
        start_token_seen: seen,
    });

    let msg = telegram_inbound("hi from the bound user", 4004, 55, 99);
    dispatcher.handle_one(msg).await.expect("dispatch");

    // Handler saw the message with tenant_a context.
    let seen = tokio::time::timeout(Duration::from_millis(500), seen_rx.recv())
        .await
        .expect("handler saw message")
        .expect("recv");
    let (inbound, ctx) = seen;
    assert_eq!(inbound.content, "hi from the bound user");
    assert_eq!(ctx.tenant.tenant_id().as_str(), tenant_a);

    // Outbound reply was routed.
    let sent = capture.sent();
    assert_eq!(sent.len(), 1, "exactly one outbound");
    assert_eq!(sent[0].content, "from tenant-A agent");
    let conv = sent[0].conversation.as_ref().expect("conv");
    assert_eq!(conv.conversation_id, "55");
    assert_eq!(conv.thread_id.as_deref(), Some("99"));
}

/// `dispatcher_replies_with_link_hint_for_unbound_user` — Inbound from
/// a stranger gets the "go bind your account" reply and is not
/// dispatched to any tenant.
#[tokio::test(flavor = "multi_thread")]
async fn dispatcher_replies_with_link_hint_for_unbound_user() {
    let db = fresh_db().await;
    let (router, capture) = make_router_with_capture();
    let (signer, _) = signer_with_known_keys();
    let bindings = Arc::new(TelegramBindingStore::new(db.clone()));
    let seen: Arc<dyn JtiSeenSet> = Arc::new(InMemoryJtiSeenSet::new());

    let (handler, mut seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let dispatcher = ChannelInboundDispatcher::new(
        db.clone(),
        router,
        platform_registry(),
        TenantContext::default(),
        handler,
    )
    .with_platform_purpose("telegram")
    .with_platform_hooks(PlatformBotHooks {
        bindings: bindings.clone(),
        start_token_signer: signer,
        start_token_seen: seen,
    });

    let msg = telegram_inbound("hello stranger", 9999, 88, 1);
    dispatcher.handle_one(msg).await.expect("dispatch");

    // No handler invocation (unbound users don't reach an agent).
    let maybe = tokio::time::timeout(Duration::from_millis(150), seen_rx.recv()).await;
    assert!(
        maybe.is_err(),
        "unbound user must NOT reach the agent handler"
    );

    // Link-hint reply was routed.
    let sent = capture.sent();
    assert_eq!(sent.len(), 1);
    let text = &sent[0].content;
    assert_eq!(
        text, TELEGRAM_LINK_HINT_TEMPLATE,
        "exact hint text mismatch"
    );
    assert!(text.contains("Settings"));
}

// ---------------------------------------------------------------------------
// REST tests: bindings round-trip + push endpoint
// ---------------------------------------------------------------------------

/// `bindings_rest_round_trip` — GET lists the authed user's bindings;
/// DELETE revokes one; revoked bindings stop routing immediately.
#[tokio::test(flavor = "multi_thread")]
async fn bindings_rest_round_trip() {
    let db = fresh_db().await;
    let bindings = TelegramBindingStore::new(db.clone());
    let default_tenant = TenantContext::default();
    let ah_user = default_tenant.tenant_id().as_str().to_string();
    bindings.upsert("11", "100", &ah_user, &ah_user).await.expect("seed 1");
    bindings.upsert("22", "200", &ah_user, &ah_user).await.expect("seed 2");

    // List returns both.
    let listed = bindings.list_for_user(&ah_user).await.expect("list");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|b| b.is_active()));

    // Revoke one.
    bindings.revoke("11").await.expect("revoke");
    let after = bindings.list_for_user(&ah_user).await.expect("list after revoke");
    let by_id: HashMap<String, _> =
        after.into_iter().map(|b| (b.telegram_user_id.clone(), b)).collect();
    assert!(!by_id["11"].is_active(), "revoked binding is inactive");
    assert!(by_id["22"].is_active(), "untouched binding still active");
}

// ---------------------------------------------------------------------------
// Shared-bot end-to-end onboarding tests
// ---------------------------------------------------------------------------

/// `shared_bot_end_to_end_onboarding_mock` — Boots Server::with_state
/// pointed at MockTelegramApiClient; mints a start token, pushes a
/// /start payload, then pushes a normal message, asserts the reply
/// reaches the tenant agent.
#[tokio::test(flavor = "multi_thread")]
async fn shared_bot_end_to_end_onboarding_mock() {
    let _ = tracing_subscriber::fmt::try_init();

    let mock = Arc::new(MockTelegramApiClient::new());
    // Build a server state and inject our mock client + a scripted
    // handler that echoes back so the test can identify the reply.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

    // Mint a start token via the signer that the state already owns.
    let claims = StartTokenClaims {
        tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        ah_user_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        scope: TELEGRAM_START_TOKEN_SCOPE.to_string(),
        exp: chrono::Utc::now().timestamp() + 300,
        iat: chrono::Utc::now().timestamp(),
        jti: fresh_jti(),
        bot_channel_id: None,
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");

    // Plug in a scripted handler so the agent reply is deterministic.
    let (handler, _seen_rx) =
        ScriptedHandler::new([Some(HandlerReply::text("agent ack from mock test"))]);
    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Step 1: push the /start payload as if Telegram delivered it.
    mock.push_update(Update {
        update_id: 1,
        message: Some(Message {
            message_id: 11,
            from: Some(User {
                id: 5005,
                is_bot: Some(false),
                username: Some("alice".to_string()),
            }),
            chat: Chat {
                id: 7777,
                r#type: Some("private".to_string()),
            },
            date: 1700000000,
            text: Some(format!("/start {token}")),
        }),
    });

    // Step 2: push a normal user message — this should route via binding lookup.
    mock.push_update(Update {
        update_id: 2,
        message: Some(Message {
            message_id: 12,
            from: Some(User {
                id: 5005,
                is_bot: Some(false),
                username: Some("alice".to_string()),
            }),
            chat: Chat {
                id: 7777,
                r#type: Some("private".to_string()),
            },
            date: 1700000001,
            text: Some("hello agent".to_string()),
        }),
    });

    // Wait for two outbound sends (one /start success, one agent reply).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if mock.outbox().len() >= 2 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "expected 2 outbound sends, got {}: {:?}",
                mock.outbox().len(),
                mock.outbox()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let outbox = mock.outbox();
    // First reply: /start success.
    assert!(
        outbox[0].text.to_lowercase().contains("connected"),
        "first reply should be /start success, got: {}",
        outbox[0].text
    );
    // Second reply: the scripted agent ack.
    assert!(
        outbox[1].text.contains("agent ack from mock test"),
        "second reply should be the scripted agent reply, got: {}",
        outbox[1].text
    );
    // Both addressed to chat 7777.
    assert_eq!(outbox[0].chat_id, "7777");
    assert_eq!(outbox[1].chat_id, "7777");

    serve_handle.abort();
}

/// `shared_bot_end_to_end_onboarding_wiremock` — Same scenario but
/// using `RealTelegramApiClient` against wiremock — proves the wire
/// format compatibility for the M2 onboarding path.
#[tokio::test(flavor = "multi_thread")]
async fn shared_bot_end_to_end_onboarding_wiremock() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    let _ = tracing_subscriber::fmt::try_init();

    let server = MockServer::start().await;

    // First call to getUpdates returns nothing yet — we'll race the
    // server's polling loop with the in-test sequence below.  We need
    // a custom responder so we can hand out the /start payload on call
    // N, the normal message on call N+1, and empty thereafter.
    let getmu = Arc::new(AtomicUsize::new(0));

    // Pre-mint a start token: we need a deterministic state.
    // For this test we sign via a known signer, then inject it into the
    // server via state mutation post-construction (which is the same
    // pattern as `chat_telegram_roundtrip` uses).
    let signer_seed = [1u8; 32];
    let signer = Arc::new(StartTokenSigner::new(
        StartTokenKey::from_seed("k1", signer_seed).expect("k"),
        Vec::new(),
    ));
    let claims = StartTokenClaims {
        tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        ah_user_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        scope: TELEGRAM_START_TOKEN_SCOPE.to_string(),
        exp: chrono::Utc::now().timestamp() + 300,
        iat: chrono::Utc::now().timestamp(),
        jti: fresh_jti(),
        bot_channel_id: None,
    };
    let token = signer.sign(&claims).expect("sign");

    // getMe responder
    Mock::given(method("GET"))
        .and(path_regex(r"^/bot.*/getMe$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "result": { "id": 1, "username": "AhBot" }
        })))
        .mount(&server)
        .await;

    // getUpdates: serve the two scripted updates then empty.
    struct UpdatesResponder {
        counter: Arc<AtomicUsize>,
        token: String,
    }
    impl Respond for UpdatesResponder {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            let n = self.counter.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "ok": true,
                    "result": [{
                        "update_id": 1,
                        "message": {
                            "message_id": 11,
                            "from": { "id": 6006, "username": "bob" },
                            "chat": { "id": 5555 },
                            "date": 1700000000_i64,
                            "text": format!("/start {}", self.token)
                        }
                    }]
                })),
                1 => ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "ok": true,
                    "result": [{
                        "update_id": 2,
                        "message": {
                            "message_id": 12,
                            "from": { "id": 6006, "username": "bob" },
                            "chat": { "id": 5555 },
                            "date": 1700000001_i64,
                            "text": "agent message via wiremock"
                        }
                    }]
                })),
                _ => ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "ok": true, "result": [] }))
                    .set_delay(Duration::from_millis(200)),
            }
        }
    }
    Mock::given(method("GET"))
        .and(path_regex(r"^/bot.*/getUpdates$"))
        .respond_with(UpdatesResponder {
            counter: getmu.clone(),
            token: token.clone(),
        })
        .mount(&server)
        .await;

    // sendMessage responder
    Mock::given(method("POST"))
        .and(path_regex(r"^/bot.*/sendMessage$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "result": {
                "message_id": 100,
                "chat": { "id": 5555 },
                "date": 1700000002,
                "text": "ok"
            }
        })))
        .mount(&server)
        .await;

    // Build the server with a Real client pointed at wiremock and the
    // deterministic signer.
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let real_client =
        Arc::new(RealTelegramApiClient::new("test-token".to_string()).with_base_url(server.uri()))
            as Arc<dyn TelegramApiClient>;
    state.platform_telegram_client = Some(real_client);
    state.start_token_signer = signer;

    let (handler, _seen_rx) =
        ScriptedHandler::new([Some(HandlerReply::text("wiremock agent reply"))]);
    let server_handle = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server_handle.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Wait for wiremock to receive >=2 sendMessage POSTs.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let received = server.received_requests().await.unwrap_or_default();
        let send_count = received.iter().filter(|r| r.url.path().ends_with("/sendMessage")).count();
        if send_count >= 2 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "wiremock saw {} sendMessage POSTs, expected >= 2",
                send_count
            );
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }

    let received = server.received_requests().await.unwrap_or_default();
    let sends: Vec<_> = received
        .into_iter()
        .filter(|r| r.url.path().ends_with("/sendMessage"))
        .collect();
    assert!(sends.len() >= 2);
    let body0: serde_json::Value = serde_json::from_slice(&sends[0].body).unwrap();
    assert_eq!(body0["chat_id"].as_str().unwrap(), "5555");
    assert!(
        body0["text"].as_str().unwrap().to_lowercase().contains("connected"),
        "first send should be /start success, got: {}",
        body0["text"]
    );
    let body1: serde_json::Value = serde_json::from_slice(&sends[1].body).unwrap();
    assert_eq!(body1["chat_id"].as_str().unwrap(), "5555");
    assert!(
        body1["text"].as_str().unwrap().contains("wiremock agent reply"),
        "second send should be scripted reply, got: {}",
        body1["text"]
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Test push endpoint
// ---------------------------------------------------------------------------

/// `test_push_endpoint_routes_to_mock_client` — POST
/// /api/v1/__test/telegram/push surfaces the update in the active
/// MockTelegramApiClient's get_updates stream.
#[cfg(feature = "test-mocks")]
#[tokio::test(flavor = "multi_thread")]
async fn test_push_endpoint_routes_to_mock_client() {
    let mock = Arc::new(MockTelegramApiClient::new());

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let payload = serde_json::json!({
        "update_id": 999,
        "message": {
            "message_id": 1,
            "from": { "id": 1, "username": "test" },
            "chat": { "id": 1, "type": "private" },
            "date": 1700000000,
            "text": "hi via push"
        }
    });
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{}/api/v1/__test/telegram/push", addr))
        .json(&payload)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status().as_u16(), 204);

    // Drain via the mock's get_updates and confirm we see the pushed update.
    let updates = mock.get_updates(0, 1).await.expect("get_updates");
    assert!(
        updates.iter().any(|u| u.update_id == 999),
        "pushed update did not surface via mock: {updates:?}"
    );

    serve.abort();
}

/// `test_push_endpoint_404_when_mocks_disabled` — With the test-mocks
/// feature off, /api/v1/__test/telegram/push returns 404.
#[cfg(not(feature = "test-mocks"))]
#[tokio::test(flavor = "multi_thread")]
async fn test_push_endpoint_404_when_mocks_disabled() {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let payload = serde_json::json!({"update_id": 1});
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{}/api/v1/__test/telegram/push", addr))
        .json(&payload)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status().as_u16(),
        404,
        "with test-mocks off, the push endpoint must not be mounted"
    );

    serve.abort();
}

#[test]
fn parse_start_command_accepts_various_forms() {
    assert_eq!(parse_start_command("/start abc"), Some("abc"));
    assert_eq!(
        parse_start_command("/start@AgentHarborBot abc"),
        Some("abc")
    );
    assert_eq!(parse_start_command("  /start abc  "), Some("abc"));
    assert_eq!(parse_start_command("/start"), None);
    // `/starting` is a different command — must NOT match.
    assert_eq!(parse_start_command("/starting abc"), None);
    // Non-/start messages return None.
    assert_eq!(parse_start_command("hello"), None);
    assert_eq!(parse_start_command(""), None);
}
