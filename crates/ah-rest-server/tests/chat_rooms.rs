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
    CHAT_ROOM_BIND_SCOPE, Chat, ChatBindingStore, ChatRoomBindingStore, JtiSeenSet, Message,
    MockTelegramApiClient, StartTokenClaims, TelegramApiClient, Update, User, fresh_jti,
};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{
    HandlerReply, WorkspaceAccessCheck, WorkspaceChoice, WorkspaceListLookup,
    test_handler::ScriptedHandler,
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
                first_name: None,
                last_name: None,
            }),
            chat: Chat {
                id: chat_id,
                r#type: Some("group".to_string()),
            },
            date: 1700000000 + update_id as u64,
            text: Some(text.to_string()),
            entities: Vec::new(),
            reply_to_message: None,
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

    // Step 2: an explicitly-addressed group message (M7 Slice 2's
    // attention classifier requires an Invoke-trigger: `/ask`, `@bot`,
    // or reply-to-bot).  The dispatcher should route this to the
    // bound workspace's agent and the scripted handler will receive it.
    push_group_message(&mock, 2, 12, group_chat_id, 5005, "/ask hello agent");

    let seen = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await;
    let (inbound, ctx) = seen.expect("handler observed inbound within timeout").expect("recv");
    assert_eq!(inbound.content, "/ask hello agent");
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

/// Fixed lookup that returns a different workspace list per
/// `ah_user_id`.  Used by `room_flow_b_in_room_workspace_picker` to
/// prove the picker filters per user.
struct PerUserWorkspaceList {
    by_user: std::collections::HashMap<String, Vec<WorkspaceChoice>>,
}

impl WorkspaceListLookup for PerUserWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    > {
        let choices = self.by_user.get(ah_user_id).cloned().unwrap_or_default();
        Box::pin(async move { Ok(choices) })
    }
}

fn push_group_message_with_user(
    mock: &MockTelegramApiClient,
    update_id: i64,
    message_id: i64,
    chat_id: i64,
    user_id: i64,
    username: &str,
    text: &str,
) {
    mock.push_update(Update {
        update_id,
        message: Some(Message {
            message_id,
            from: Some(User {
                id: user_id,
                is_bot: Some(false),
                username: Some(username.to_string()),
                ..Default::default()
            }),
            chat: Chat {
                id: chat_id,
                r#type: Some("group".to_string()),
            },
            date: 1700000000 + update_id as u64,
            text: Some(text.to_string()),
            ..Default::default()
        }),
    });
}

/// M7 Slice 2 verification: `room_flow_b_in_room_workspace_picker`.
///
/// Two users, each privately bound under the default tenant.  Inject a
/// `WorkspaceListLookup` that gives user 1 two workspaces and user 2
/// one workspace.  Run `/connect` in two different groups and assert:
/// - user 1's picker lists `acme/web` + `acme/infra`,
/// - user 1's selection of `2` binds `ws-b`,
/// - user 2's picker lists only `beta-corp/api` (NOT user 1's
///   workspaces — cross-user contamination check),
/// - user 2's selection binds `ws-c` to a DIFFERENT room.
#[tokio::test(flavor = "multi_thread")]
async fn room_flow_b_in_room_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let mock = Arc::new(MockTelegramApiClient::new());
    mock.set_identity(ah_bot_manager::BotIdentity {
        id: 99,
        username: "AgentHarborBot".to_string(),
    });

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config).await.expect("deps").into_state();
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

    // Seed per-user workspace lookups.
    let mut by_user: std::collections::HashMap<String, Vec<WorkspaceChoice>> =
        std::collections::HashMap::new();
    by_user.insert(
        "ah-user-1".to_string(),
        vec![
            WorkspaceChoice {
                tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                workspace_id: "ws-a".to_string(),
                display_name: "acme/web".to_string(),
            },
            WorkspaceChoice {
                tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                workspace_id: "ws-b".to_string(),
                display_name: "acme/infra".to_string(),
            },
        ],
    );
    by_user.insert(
        "ah-user-2".to_string(),
        vec![WorkspaceChoice {
            tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-c".to_string(),
            display_name: "beta-corp/api".to_string(),
        }],
    );
    state.chat_workspace_list =
        Some(Arc::new(PerUserWorkspaceList { by_user }) as Arc<dyn WorkspaceListLookup>);

    // Pre-seed both users' private bindings so `/connect` (no-token)
    // recognizes them as known identities.
    let bindings: Arc<ChatBindingStore> = state.chat_bindings.clone();
    bindings
        .upsert(
            "telegram",
            "1001", // user 1's platform_user_id
            "8001", // private DM chat
            ah_local_db::DEFAULT_TENANT_ID,
            "ah-user-1",
        )
        .await
        .expect("user 1 binding");
    bindings
        .upsert(
            "telegram",
            "2002",
            "8002",
            ah_local_db::DEFAULT_TENANT_ID,
            "ah-user-2",
        )
        .await
        .expect("user 2 binding");

    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();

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

    // User 1's group.
    let group_a: i64 = -100000001;
    // User 2's (different) group.
    let group_b: i64 = -100000002;

    // ---- User 1 runs /connect ----
    push_group_message_with_user(&mock, 1, 11, group_a, 1001, "alice", "/connect");

    // Wait for the picker reply listing acme/web + acme/infra.
    poll_until(
        "user 1 picker listed acme/web + acme/infra",
        Duration::from_secs(10),
        || {
            let mock = mock.clone();
            async move {
                let out = mock.outbox();
                out.iter().any(|m| {
                    m.chat_id == group_a.to_string()
                        && m.text.contains("acme/web")
                        && m.text.contains("acme/infra")
                })
            }
        },
    )
    .await;
    // Cross-user contamination guard: user 1's picker MUST NOT include
    // beta-corp/api.
    let user1_picker_text = mock
        .outbox()
        .iter()
        .find(|m| m.chat_id == group_a.to_string() && m.text.contains("acme/web"))
        .map(|m| m.text.clone())
        .expect("user 1 picker text");
    assert!(
        !user1_picker_text.contains("beta-corp/api"),
        "user 1's picker leaked user 2's workspaces; text was: {user1_picker_text}"
    );

    // User 1 picks #2 (acme/infra → ws-b).
    push_group_message_with_user(&mock, 2, 12, group_a, 1001, "alice", "2");
    poll_until(
        "user 1 binding lands for ws-b",
        Duration::from_secs(10),
        || {
            let room_store = room_store.clone();
            async move {
                room_store
                    .get_active("telegram", &group_a.to_string())
                    .await
                    .ok()
                    .flatten()
                    .map(|b| b.is_active() && b.workspace_id == "ws-b")
                    .unwrap_or(false)
            }
        },
    )
    .await;

    let binding_a = room_store
        .get_active("telegram", &group_a.to_string())
        .await
        .expect("get")
        .expect("present");
    assert_eq!(binding_a.workspace_id, "ws-b");
    assert_eq!(binding_a.bound_by_ah_user_id, "ah-user-1");
    assert_eq!(binding_a.tenant_id, ah_local_db::DEFAULT_TENANT_ID);

    // ---- User 2 runs /connect in a DIFFERENT group ----
    push_group_message_with_user(&mock, 3, 13, group_b, 2002, "bob", "/connect");
    poll_until(
        "user 2 picker listed beta-corp/api",
        Duration::from_secs(10),
        || {
            let mock = mock.clone();
            async move {
                let out = mock.outbox();
                out.iter()
                    .any(|m| m.chat_id == group_b.to_string() && m.text.contains("beta-corp/api"))
            }
        },
    )
    .await;
    let user2_picker_text = mock
        .outbox()
        .iter()
        .find(|m| m.chat_id == group_b.to_string() && m.text.contains("beta-corp/api"))
        .map(|m| m.text.clone())
        .expect("user 2 picker text");
    // Cross-user contamination guard the other way: user 2's picker
    // MUST NOT include acme/web or acme/infra.
    assert!(
        !user2_picker_text.contains("acme/web") && !user2_picker_text.contains("acme/infra"),
        "user 2's picker leaked user 1's workspaces; text was: {user2_picker_text}"
    );

    // User 2 selects #1 → ws-c.  Use the `/connect 1` form to exercise
    // the alternative selection syntax.
    push_group_message_with_user(&mock, 4, 14, group_b, 2002, "bob", "/connect 1");
    poll_until(
        "user 2 binding lands for ws-c",
        Duration::from_secs(10),
        || {
            let room_store = room_store.clone();
            async move {
                room_store
                    .get_active("telegram", &group_b.to_string())
                    .await
                    .ok()
                    .flatten()
                    .map(|b| b.is_active() && b.workspace_id == "ws-c")
                    .unwrap_or(false)
            }
        },
    )
    .await;
    let binding_b = room_store
        .get_active("telegram", &group_b.to_string())
        .await
        .expect("get")
        .expect("present");
    assert_eq!(binding_b.workspace_id, "ws-c");
    assert_eq!(binding_b.bound_by_ah_user_id, "ah-user-2");

    serve_handle.abort();
}
