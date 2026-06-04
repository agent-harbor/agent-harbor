// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 Slice 2 verification: agent-facing chat tools.
//!
//! Covers:
//! - `agent_tool_chat_search_messages` — POST
//!   `/api/v1/chat/tools/search-messages` matches buffered rows; cross-
//!   tenant queries CANNOT see another tenant's history.
//! - `agent_tool_chat_get_user_and_list_room_members` — POST
//!   `/api/v1/chat/tools/get-user` and `/list-room-members` against a
//!   `MockTelegramApiClient` with seeded `getChatMember` /
//!   `getChatAdministrators` data; the AH-binding-status enrichment
//!   surfaces correctly.

use ah_bot_manager::{
    ChatBindingStore, ChatMember, MockTelegramApiClient, TelegramApiClient, User,
};
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageRecord, ChannelMessageStore, DEFAULT_TENANT_ID,
    TenantContext, TenantId,
};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use std::sync::Arc;

/// `agent_tool_chat_search_messages` — POST search-messages over a
/// seeded channel_messages corpus.
#[tokio::test(flavor = "multi_thread")]
async fn agent_tool_chat_search_messages() {
    let _ = tracing_subscriber::fmt::try_init();

    let mock = Arc::new(MockTelegramApiClient::new());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config).await.expect("deps").into_state();
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

    let db = state.db.clone();

    // Seed channel_messages directly under two tenants so we can
    // assert cross-tenant isolation.
    let tenant_default = TenantContext::new(TenantId::new(DEFAULT_TENANT_ID).unwrap());
    let other_tenant_id = "55555555-5555-5555-5555-555555555555";
    let tenant_other = TenantContext::new(TenantId::new(other_tenant_id).unwrap());

    let store_default = ChannelMessageStore::new(db.pool(), &tenant_default);
    let store_other = ChannelMessageStore::new(db.pool(), &tenant_other);
    for (i, (sender, text)) in [
        ("alice", "lunch: pizza?"),
        ("alice", "build failed on main"),
        ("bob", "I'll grab a pizza too"),
        ("bob", "what's the build status?"),
        ("alice", "any updates on the bug?"),
    ]
    .iter()
    .enumerate()
    {
        store_default
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: "telegram".to_string(),
                conversation_id: "-100777".to_string(),
                external_message_id: Some(format!("ext-{i}")),
                timestamp: 1700000000 + i as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: sender.to_string(),
                content: text.to_string(),
                session_id: Some("ses-1".to_string()),
                created_at: String::new(),
            })
            .await
            .expect("seed inbound");
    }
    // Add a foreign-tenant row whose content collides with a query
    // term — must NOT appear in the default-tenant search.
    store_other
        .insert(&ChannelMessageRecord {
            id: 0,
            channel_type: "telegram".to_string(),
            conversation_id: "-200888".to_string(),
            external_message_id: Some("ext-other".to_string()),
            timestamp: 1700001000,
            direction: ChannelMessageDirection::Inbound,
            sender: "carol".to_string(),
            content: "pizza party in beta-corp/api".to_string(),
            session_id: Some("ses-other".to_string()),
            created_at: String::new(),
        })
        .await
        .expect("seed foreign-tenant row");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::new();

    // Search for "pizza" — default tenant should return TWO rows from
    // its own corpus, NOT the foreign-tenant pizza row.
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/search-messages"))
        .json(&serde_json::json!({"query": "pizza"}))
        .send()
        .await
        .expect("HTTP");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.expect("JSON");
    let messages = body["messages"].as_array().expect("array");
    let contents: Vec<String> = messages
        .iter()
        .filter_map(|m| m["content"].as_str().map(String::from))
        .collect();
    assert_eq!(
        contents.len(),
        2,
        "search should match exactly two rows from default tenant; got: {contents:?}"
    );
    assert!(
        contents.iter().all(|c| c.contains("pizza")),
        "every match must contain the query: {contents:?}"
    );
    assert!(
        !contents.iter().any(|c| c.contains("beta-corp/api")),
        "default-tenant search MUST NOT surface the foreign tenant's row: {contents:?}"
    );

    // Search for "build" — should match TWO rows ("build failed on main",
    // "what's the build status?").
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/search-messages"))
        .json(&serde_json::json!({"query": "build", "limit": 50}))
        .send()
        .await
        .expect("HTTP");
    let body: serde_json::Value = resp.json().await.expect("JSON");
    let messages = body["messages"].as_array().expect("array");
    assert_eq!(messages.len(), 2);

    // Filter by room_id: searching with a room_id that doesn't match
    // returns zero results.
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/search-messages"))
        .json(&serde_json::json!({"query": "pizza", "room_id": "-300999"}))
        .send()
        .await
        .expect("HTTP");
    let body: serde_json::Value = resp.json().await.expect("JSON");
    assert!(
        body["messages"].as_array().expect("array").is_empty(),
        "wrong room_id should yield no matches"
    );

    // Recent-history of the seeded room — returns 5 rows in ascending
    // timestamp order.
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/recent-history"))
        .json(&serde_json::json!({"room_id": "-100777", "n": 10}))
        .send()
        .await
        .expect("HTTP");
    let body: serde_json::Value = resp.json().await.expect("JSON");
    let messages = body["messages"].as_array().expect("array");
    assert_eq!(messages.len(), 5);
    // The first row's timestamp must be earliest.
    assert!(
        messages[0]["timestamp"].as_i64().unwrap() < messages[4]["timestamp"].as_i64().unwrap()
    );

    serve_handle.abort();
}

/// `agent_tool_chat_get_user_and_list_room_members` — POST
/// `/api/v1/chat/tools/get-user` + `/list-room-members` and assert the
/// shape + the AH-binding-status enrichment.
#[tokio::test(flavor = "multi_thread")]
async fn agent_tool_chat_get_user_and_list_room_members() {
    let _ = tracing_subscriber::fmt::try_init();

    let mock = Arc::new(MockTelegramApiClient::new());

    let group_chat_id: i64 = -100222333;
    // Seed Telegram admins for the group.
    let admins = vec![
        ChatMember {
            user: User {
                id: 5001,
                is_bot: Some(false),
                username: Some("alice".to_string()),
                first_name: Some("Alice".to_string()),
                last_name: Some("Anderson".to_string()),
            },
            status: "creator".to_string(),
        },
        ChatMember {
            user: User {
                id: 5002,
                is_bot: Some(false),
                username: Some("bob".to_string()),
                first_name: Some("Bob".to_string()),
                last_name: None,
            },
            status: "administrator".to_string(),
        },
        ChatMember {
            user: User {
                id: 5003,
                is_bot: Some(false),
                username: Some("carol".to_string()),
                first_name: Some("Carol".to_string()),
                last_name: None,
            },
            status: "administrator".to_string(),
        },
    ];
    mock.set_chat_administrators(group_chat_id, admins);
    mock.set_chat_members_count(group_chat_id, 42);

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let mut state = DefaultServerDependencies::new(config).await.expect("deps").into_state();
    state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

    // Pre-seed an AH binding for user 5001 so the enrichment kicks in.
    let bindings: Arc<ChatBindingStore> = state.chat_bindings.clone();
    bindings
        .upsert(
            "telegram",
            "5001",
            "8001",
            DEFAULT_TENANT_ID,
            "ah-user-alice",
        )
        .await
        .expect("alice binding");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: ":memory:".to_string(),
        ..ServerConfig::default()
    };
    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let server = Server::with_state(config, state)
        .await
        .expect("server")
        .with_chat_handler(handler);
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let client = reqwest::Client::new();

    // chat_get_user(alice) → AH-bound (alice has a chat_user_bindings row).
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/get-user"))
        .json(&serde_json::json!({
            "network": "telegram",
            "room_id": group_chat_id.to_string(),
            "platform_user_id": "5001",
        }))
        .send()
        .await
        .expect("HTTP");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.expect("JSON");
    let user = &body["user"];
    assert_eq!(user["platform_user_id"], "5001");
    assert_eq!(user["username"], "alice");
    assert_eq!(user["display_name"], "Alice Anderson");
    let ah = &body["ah_binding_status"];
    assert_eq!(ah["tenant_id"], DEFAULT_TENANT_ID);

    // chat_get_user(bob) → UNBOUND (no binding row).
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/get-user"))
        .json(&serde_json::json!({
            "network": "telegram",
            "room_id": group_chat_id.to_string(),
            "platform_user_id": "5002",
        }))
        .send()
        .await
        .expect("HTTP");
    let body: serde_json::Value = resp.json().await.expect("JSON");
    assert_eq!(body["user"]["username"], "bob");
    assert!(
        body.get("ah_binding_status").map(|v| v.is_null()).unwrap_or(true),
        "bob is unbound; ah_binding_status must be absent/null. body: {body}"
    );

    // chat_list_room_members → three admins, alice enriched with
    // ah_binding_status.
    let resp = client
        .post(format!("http://{addr}/api/v1/chat/tools/list-room-members"))
        .json(&serde_json::json!({
            "network": "telegram",
            "room_id": group_chat_id.to_string(),
        }))
        .send()
        .await
        .expect("HTTP");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.expect("JSON");
    let members = body["members"].as_array().expect("array");
    assert_eq!(members.len(), 3);
    assert_eq!(body["total_members"].as_u64().unwrap(), 42);

    // Alice is enriched; bob + carol are not.
    let alice = members.iter().find(|m| m["username"] == "alice").expect("alice present");
    assert_eq!(alice["status"], "creator");
    assert_eq!(alice["ah_binding_status"]["tenant_id"], DEFAULT_TENANT_ID);
    let bob = members.iter().find(|m| m["username"] == "bob").expect("bob present");
    assert_eq!(bob["status"], "administrator");
    assert!(
        bob.get("ah_binding_status").map(|v| v.is_null()).unwrap_or(true),
        "bob has no AH binding; status field must be absent/null. got: {bob}"
    );

    serve_handle.abort();
}
