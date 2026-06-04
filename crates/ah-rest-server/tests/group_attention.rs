// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 Slice 2 verification: group-chat attention model.
//!
//! Covers two M7 verification entries:
//! - `attention_buffer_vs_invoke_classifier` — table-driven over the
//!   addressed / un-addressed corpus.
//! - `attention_buffer_persists_unaddressed_messages` — five
//!   un-addressed messages followed by an `@bot` question; the buffer
//!   row count grows and the agent's invoke sees the full turn-cluster.

use ah_bot_manager::{
    Chat, ChatRoomBindingStore, Message, MessageEntity, MockTelegramApiClient, TelegramApiClient,
    Update, User,
};
use ah_core::communication::{ChatKind, ConversationContext, InboundMessage, MessageReplyContext};
use ah_local_db::{
    ChannelMessageFilter, ChannelMessageStore, DEFAULT_TENANT_ID, TenantContext, TenantId,
};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::group_attention::{Attention, AttentionClassifier};
use std::sync::Arc;
use std::time::Duration;

fn group_msg(text: &str) -> InboundMessage {
    InboundMessage {
        content: text.to_string(),
        sender: "alice".to_string(),
        platform_user_id: Some("8008".to_string()),
        channel_type: "telegram".to_string(),
        conversation: Some(ConversationContext {
            conversation_id: "-100200300".to_string(),
            thread_id: Some("42".to_string()),
            channel_type: "telegram".to_string(),
            reply_to: None,
            chat_kind: Some(ChatKind::Group),
        }),
        timestamp: 1700000000,
        mentions: Vec::new(),
        reply_to: None,
    }
}

fn private_msg(text: &str) -> InboundMessage {
    let mut m = group_msg(text);
    if let Some(c) = m.conversation.as_mut() {
        c.chat_kind = Some(ChatKind::Private);
    }
    m
}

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

/// `attention_buffer_vs_invoke_classifier` — table-driven test over
/// the corpus described in the M7 verification entry.
#[tokio::test(flavor = "multi_thread")]
async fn attention_buffer_vs_invoke_classifier() {
    let classifier = AttentionClassifier::new(
        "10".to_string(),
        "AgentHarborBot".to_string(),
        AttentionClassifier::default_slash_commands(),
    );

    // 1. Plain group text → Buffer.
    let m = group_msg("lunch ideas?");
    assert_eq!(classifier.classify(&m), Attention::Buffer);

    // 2. Explicit @bot entity mention → Invoke.
    let mut m = group_msg("hey @AgentHarborBot ping");
    m.mentions = vec!["@AgentHarborBot".to_string()];
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // 3. text_mention-style numeric id mention → Invoke.
    let mut m = group_msg("ping");
    m.mentions = vec!["10".to_string()];
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // 4. Reply-to-bot → Invoke.
    let mut m = group_msg("yes please");
    m.reply_to = Some(MessageReplyContext {
        platform_user_id: "10".to_string(),
        message_id: "9".to_string(),
    });
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // 5. Reply to some other user → Buffer.
    let mut m = group_msg("yes please");
    m.reply_to = Some(MessageReplyContext {
        platform_user_id: "999".to_string(),
        message_id: "9".to_string(),
    });
    assert_eq!(classifier.classify(&m), Attention::Buffer);

    // 6. /ask slash command → Invoke.
    let m = group_msg("/ask what is going on?");
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // 7. /ask@bot variant → Invoke.
    let m = group_msg("/ask@AgentHarborBot what is going on?");
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // 8. /unrelated slash command → Buffer.
    let m = group_msg("/unrelated heya");
    assert_eq!(classifier.classify(&m), Attention::Buffer);

    // 9. Near-miss prefix /asking → Buffer (NOT /ask).
    let m = group_msg("/asking is a verb");
    assert_eq!(classifier.classify(&m), Attention::Buffer);

    // 10. DM falls through to Invoke even with no other signals.
    let m = private_msg("hi");
    assert_eq!(classifier.classify(&m), Attention::Invoke);

    // 11. Lookalike text-only mention with empty entity list → Buffer.
    //
    // The text contains a string that resembles the bot's handle but
    // the transport did NOT surface it as an entity, so we MUST NOT
    // treat it as a mention.
    let m = group_msg("hi @AgentHarborBot_lookalike still here");
    assert_eq!(classifier.classify(&m), Attention::Buffer);

    // 12. /status and /work also invoke (workspace-configured set).
    let m = group_msg("/status please");
    assert_eq!(classifier.classify(&m), Attention::Invoke);
    let m = group_msg("/work on the bug");
    assert_eq!(classifier.classify(&m), Attention::Invoke);
}

/// `attention_buffer_persists_unaddressed_messages` — five un-addressed
/// messages followed by an `@bot` question.  Asserts:
/// - the bound workspace's `channel_messages` table contains all 6 rows,
/// - the agent's invoke handler receives the 6th (`@bot`) message.
#[tokio::test(flavor = "multi_thread")]
async fn attention_buffer_persists_unaddressed_messages() {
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

    // Retain handles we need after move-into-server.
    let db_arc = state.db.clone();
    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();

    // Pre-bind the group to a workspace under the default tenant so
    // the dispatcher routes through the buffer-classify-invoke path.
    let group_chat_id: i64 = -100123456;
    room_store
        .upsert(
            "telegram",
            &group_chat_id.to_string(),
            DEFAULT_TENANT_ID,
            "ws-buffer",
            "user-buffer",
        )
        .await
        .expect("seed binding");

    let (handler, mut seen_rx) = ScriptedHandler::new([Some(HandlerReply::text("ack from agent"))]);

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

    // Push 5 un-addressed messages.
    for (i, txt) in [
        "what's the build status?",
        "I'll grab lunch soon",
        "anyone seen the bug in main?",
        "let's brainstorm later",
        "five un-addressed",
    ]
    .iter()
    .enumerate()
    {
        mock.push_update(Update {
            update_id: (i as i64) + 1,
            message: Some(Message {
                message_id: (i as i64) + 100,
                from: Some(User {
                    id: 5005,
                    is_bot: Some(false),
                    username: Some("alice".to_string()),
                    first_name: Some("Alice".to_string()),
                    last_name: None,
                }),
                chat: Chat {
                    id: group_chat_id,
                    r#type: Some("group".to_string()),
                },
                date: 1700000000 + i as u64,
                text: Some(txt.to_string()),
                entities: Vec::new(),
                reply_to_message: None,
            }),
        });
    }

    // Push the @bot question with an entity-level mention so the
    // classifier flips to Invoke.
    mock.push_update(Update {
        update_id: 10,
        message: Some(Message {
            message_id: 200,
            from: Some(User {
                id: 5005,
                is_bot: Some(false),
                username: Some("alice".to_string()),
                first_name: Some("Alice".to_string()),
                last_name: None,
            }),
            chat: Chat {
                id: group_chat_id,
                r#type: Some("group".to_string()),
            },
            date: 1700000999,
            text: Some("@AgentHarborBot what's the latest?".to_string()),
            entities: vec![MessageEntity {
                kind: "mention".to_string(),
                offset: 0,
                length: 15,
                user: None,
            }],
            reply_to_message: None,
        }),
    });

    // Wait for the handler to observe the @bot question (only one
    // Invoke for the cluster of 6 messages).
    let recv = tokio::time::timeout(Duration::from_secs(10), seen_rx.recv())
        .await
        .expect("timeout");
    let (inbound, ctx) = recv.expect("recv");
    assert!(
        inbound.content.contains("what's the latest"),
        "agent must see the @bot question; got: {:?}",
        inbound.content
    );
    let tenant_id = ctx.tenant.tenant_id().as_str().to_string();
    assert_eq!(tenant_id, DEFAULT_TENANT_ID);

    // Assert ALL 6 inbound rows landed in channel_messages for the
    // bound tenant.  Poll because the dispatcher path is async.
    let tenant_ctx =
        TenantContext::new(TenantId::new(DEFAULT_TENANT_ID).expect("tenant id parses"));
    let chat_id_str = group_chat_id.to_string();
    let db = db_arc.clone();
    let chat_id_for_poll = chat_id_str.clone();
    let tenant_for_poll = tenant_ctx.clone();
    poll_until(
        "6 inbound rows in channel_messages",
        Duration::from_secs(10),
        move || {
            let db = db.clone();
            let chat_id = chat_id_for_poll.clone();
            let tenant = tenant_for_poll.clone();
            async move {
                let store = ChannelMessageStore::new(db.pool(), &tenant);
                let rows = store
                    .list(&ChannelMessageFilter {
                        channel_type: Some("telegram".to_string()),
                        conversation_id: Some(chat_id.clone()),
                        session_id: None,
                        since_timestamp: None,
                        limit: Some(50),
                    })
                    .await
                    .unwrap_or_default();
                let inbound_rows: Vec<_> = rows
                    .iter()
                    .filter(|r| {
                        matches!(r.direction, ah_local_db::ChannelMessageDirection::Inbound)
                    })
                    .collect();
                inbound_rows.len() >= 6
            }
        },
    )
    .await;

    // Final assertion on the persisted history: 5 un-addressed + the
    // @bot question, in timestamp order.
    let store = ChannelMessageStore::new(db_arc.pool(), &tenant_ctx);
    let rows = store
        .list(&ChannelMessageFilter {
            channel_type: Some("telegram".to_string()),
            conversation_id: Some(chat_id_str.clone()),
            session_id: None,
            since_timestamp: None,
            limit: Some(50),
        })
        .await
        .expect("list");
    let inbound_rows: Vec<_> = rows
        .iter()
        .filter(|r| matches!(r.direction, ah_local_db::ChannelMessageDirection::Inbound))
        .collect();
    assert_eq!(
        inbound_rows.len(),
        6,
        "expected 5 un-addressed + the @bot question to all be persisted; got rows: {:?}",
        inbound_rows
            .iter()
            .map(|r| (r.timestamp, r.content.clone()))
            .collect::<Vec<_>>()
    );
    let last = inbound_rows.last().unwrap();
    assert!(
        last.content.contains("what's the latest"),
        "last persisted row should be the @bot question"
    );

    serve_handle.abort();
}
