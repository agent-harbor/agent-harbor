// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 (Telegram-Chat initiative) Slice 1 verification tests.
//!
//! Covers the new group-room binding REST surface + the dispatcher's
//! `/connect <token>` (Flow A) handler end-to-end against a
//! `MockTelegramApiClient`.  See `Telegram-Chat.milestones.org` §"M7
//! verification" for the spec.
//!
//! Slice 2 + 3 verification tests (`room_flow_b_in_room_workspace_picker`,
//! attention model, agent tools, RBAC) live in their own files.

use ah_bot_manager::{
    CHAT_ROOM_BIND_SCOPE, Chat, ChatRoomBindingStore, JtiSeenSet, Message, MockTelegramApiClient,
    StartTokenClaims, TelegramApiClient, Update, User, fresh_jti,
};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{
    HandlerReply, WorkspaceAccessCheck, test_handler::ScriptedHandler,
};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use std::sync::Arc;
use std::time::Duration;

/// Build the AppState used by every test in this file: a Server backed
/// by `DefaultServerDependencies` with the platform-bot Telegram client
/// replaced by a `MockTelegramApiClient`.  Returns the AppState (so
/// tests can read the room-binding store / start-token signer / db
/// directly) and the mock.
async fn build_test_state() -> (ah_rest_server::state::AppState, Arc<MockTelegramApiClient>) {
    let mock = Arc::new(MockTelegramApiClient::new());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config).await.expect("deps").into_state();
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);
    (state, mock)
}

/// Helper: mint a fresh room-bind JWT via the state's signer.
fn mint_room_token(
    state: &ah_rest_server::state::AppState,
    workspace_id: &str,
    ttl_secs: i64,
) -> (String, StartTokenClaims) {
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "telegram".to_string(),
        tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        ah_user_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        scope: CHAT_ROOM_BIND_SCOPE.to_string(),
        exp: now + ttl_secs,
        iat: now,
        jti: fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(workspace_id.to_string()),
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");
    (token, claims)
}

/// Helper: push a group-chat message through the mock.
fn push_group_message(
    mock: &MockTelegramApiClient,
    update_id: i64,
    message_id: i64,
    chat_id: i64,
    user_id: i64,
    text: &str,
) {
    mock.push_update(Update {
        update_id,
        message: Some(Message {
            message_id,
            from: Some(User {
                id: user_id,
                is_bot: Some(false),
                username: Some("alice".to_string()),
            }),
            chat: Chat {
                id: chat_id,
                r#type: Some("group".to_string()),
            },
            date: 1700000000 + update_id as u64,
            text: Some(text.to_string()),
        }),
    });
}

/// Test access-checker that returns a configured boolean for every
/// query.  Used by `room_authorization_invariant_revoked_access_blocks_flow_a`
/// to flip the dispatcher's access check to "deny" before the JTI is
/// consumed.
struct FixedAccessCheck(bool);

impl WorkspaceAccessCheck for FixedAccessCheck {
    fn has_access<'a>(
        &'a self,
        _tenant_id: &'a str,
        _workspace_id: &'a str,
        _ah_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, anyhow::Error>> + Send + 'a>>
    {
        let allowed = self.0;
        Box::pin(async move { Ok(allowed) })
    }
}

/// Sleep-poll helper for assertions that fire once the dispatcher has
/// processed an asynchronously-pushed update.  Returns once `f` succeeds
/// or panics on timeout.
async fn poll_until<F, Fut>(label: &str, deadline: Duration, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let end = std::time::Instant::now() + deadline;
    loop {
        if f().await {
            return;
        }
        if std::time::Instant::now() >= end {
            panic!("timed out waiting for: {label}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// M7 verification: `room_token_flow_a_round_trip`.
///
/// Mint a room-bind JWT, push a group `/connect <token>` update through
/// the mock; assert: a `chat_room_bindings` row appears with
/// `(channel_type="telegram", workspace_id="ws-1", bound_by_ah_user_id ==
/// claims.ah_user_id)`.  Then push a normal group message and assert
/// the dispatcher routes it to the bound workspace's agent (the
/// scripted handler sees it).
#[tokio::test(flavor = "multi_thread")]
async fn room_token_flow_a_round_trip() {
    let _ = tracing_subscriber::fmt::try_init();

    let (state, mock) = build_test_state().await;
    let workspace_id = "ws-1";

    // Mint the token directly (Flow A's REST path is exercised by the
    // start_token_signer; the WebUI endpoint is unit-covered separately).
    let (token, claims) = mint_room_token(&state, workspace_id, 300);

    // Stash references we need after move-into-server.
    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();

    // Wire a scripted handler so we can detect the post-bind agent invoke.
    let (handler, mut seen_rx) =
        ScriptedHandler::new([Some(HandlerReply::text("agent ack from m7 slice 1"))]);

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let group_chat_id: i64 = -100200300;

    // Step 1: push `/connect <token>` from a group chat.
    push_group_message(
        &mock,
        1,
        11,
        group_chat_id,
        5005,
        &format!("/connect {token}"),
    );

    // Wait for the binding row to appear.
    let room_store_for_poll = room_store.clone();
    poll_until(
        "chat_room_bindings row for the group",
        Duration::from_secs(10),
        move || {
            let s = room_store_for_poll.clone();
            async move {
                s.get_active("telegram", &group_chat_id.to_string())
                    .await
                    .ok()
                    .flatten()
                    .map(|b| b.is_active())
                    .unwrap_or(false)
            }
        },
    )
    .await;

    let binding = room_store
        .get_active("telegram", &group_chat_id.to_string())
        .await
        .expect("get_active")
        .expect("binding present");
    assert_eq!(binding.channel_type, "telegram");
    assert_eq!(binding.workspace_id, workspace_id);
    assert_eq!(binding.tenant_id, claims.tenant_id);
    assert_eq!(binding.bound_by_ah_user_id, claims.ah_user_id);
    assert!(binding.is_active(), "binding is active");

    // The `/connect` reply went out via the mock outbox.
    poll_until(
        "/connect confirmation reply in mock outbox",
        Duration::from_secs(5),
        || {
            let mock = mock.clone();
            async move {
                mock.outbox()
                    .iter()
                    .any(|m| m.text.to_lowercase().contains("connected to workspace"))
            }
        },
    )
    .await;

    // Step 2: a normal group message — the dispatcher should route it
    // through the bound workspace's agent.  The scripted handler will
    // receive the message.
    push_group_message(&mock, 2, 12, group_chat_id, 5005, "hello agent");

    let seen = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await;
    let (inbound, ctx) = seen.expect("handler observed inbound within timeout").expect("recv");
    assert_eq!(inbound.content, "hello agent");
    assert_eq!(ctx.tenant.tenant_id().as_str(), claims.tenant_id);

    // The agent reply also went out.
    poll_until("agent reply in mock outbox", Duration::from_secs(5), || {
        let mock = mock.clone();
        async move { mock.outbox().iter().any(|m| m.text.contains("agent ack from m7 slice 1")) }
    })
    .await;

    serve_handle.abort();
}

/// M7 verification: `room_authorization_invariant_revoked_access_blocks_flow_a`.
///
/// Mint a room-token, simulate access revocation BEFORE consuming the
/// token, push `/connect <token>` from a group.  Assert:
/// - NO `chat_room_bindings` row inserted.
/// - The room handler replies with a "no longer have access" message.
/// - The JTI is NOT marked seen (so the rejection leaves the token
///   redeemable once access is restored — only its expiry can kill it).
#[tokio::test(flavor = "multi_thread")]
async fn room_authorization_invariant_revoked_access_blocks_flow_a() {
    let _ = tracing_subscriber::fmt::try_init();

    let (mut state, mock) = build_test_state().await;
    let workspace_id = "ws-revoked";

    // Plant the access-checker that denies for this user/workspace.
    state.chat_workspace_access =
        Some(Arc::new(FixedAccessCheck(false)) as Arc<dyn WorkspaceAccessCheck>);

    let (token, _claims) = mint_room_token(&state, workspace_id, 300);

    // Capture the JTI so we can assert later that it was NOT marked
    // seen.  Re-decode (no consume) via the state's signer.
    let claims_decoded = state.start_token_signer.verify(&token).expect("verify token");
    let jti = claims_decoded.jti.clone();

    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();
    let seen_set: Arc<ah_bot_manager::DbJtiSeenSet> = state.start_token_seen.clone();

    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let group_chat_id: i64 = -100500700;

    // Push `/connect <token>` from a group.
    push_group_message(
        &mock,
        1,
        11,
        group_chat_id,
        8008,
        &format!("/connect {token}"),
    );

    // Wait for the "no longer have access" reply.
    poll_until(
        "access-revoked reply in mock outbox",
        Duration::from_secs(10),
        || {
            let mock = mock.clone();
            let workspace_id = workspace_id.to_string();
            async move {
                mock.outbox().iter().any(|m| {
                    let lower = m.text.to_lowercase();
                    lower.contains("no longer have access") && m.text.contains(&workspace_id)
                })
            }
        },
    )
    .await;

    // No binding was inserted.
    let binding = room_store
        .get_active("telegram", &group_chat_id.to_string())
        .await
        .expect("get_active");
    assert!(
        binding.is_none(),
        "no room binding row may exist after access-revoked rejection, got: {:?}",
        binding
    );

    // CRITICAL: the JTI was NOT marked seen — the rejection is final
    // for the current user/access-state, but the token itself stays
    // redeemable (so once access is restored a fresh `/connect` works).
    // We probe by calling `mark_used` ourselves: if it returns `true`
    // ("fresh consumption"), that proves the dispatcher did not
    // consume the JTI on the access-revoked branch.
    let was_fresh = seen_set.mark_used(&jti).expect("mark_used should succeed");
    assert!(
        was_fresh,
        "JTI must NOT be marked seen after access-revoked rejection"
    );

    serve_handle.abort();
}

/// Sanity: a fresh DB carries the M7 `chat_room_bindings` table — the
/// store round-trips an insert + lookup.  This is a behavioral proxy
/// for the migration: if any of the three M7 tables were missing the
/// `ChatRoomBindingStore::upsert` would surface a SQL error.  The
/// forward-compat `chat_org_installs` + `chat_rbac_mappings` tables
/// are covered by the bot-manager-level row_to_binding / migration
/// regression tests.
#[tokio::test(flavor = "multi_thread")]
async fn m7_migration_chat_rooms_table_round_trips() {
    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("open db"));
    let store = ChatRoomBindingStore::new(db);

    let binding = store
        .upsert(
            "telegram",
            "-123",
            ah_local_db::DEFAULT_TENANT_ID,
            "ws-migration-test",
            "user-migration-test",
        )
        .await
        .expect("upsert against freshly-migrated DB");
    assert!(binding.is_active());
    assert_eq!(binding.workspace_id, "ws-migration-test");
}
