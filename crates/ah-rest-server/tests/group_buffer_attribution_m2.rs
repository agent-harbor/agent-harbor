// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M2** verification
//! `e2e_group_buffer_rendered_with_per_sender_attribution`.
//!
//! Several un-addressed group messages from distinct senders are buffered into
//! `channel_messages`; when a later `@bot` message flips the attention
//! classifier to Invoke, the dispatcher assembles the buffered turn-cluster into
//! a run of **per-sender attributed lines** and hands it to the agent handler on
//! `HandlerContext::ambient_buffer` — so "what did the team just decide?" reads
//! with attribution rather than as an anonymous block.
//!
//! Only the transport (mock Telegram) and the agent handler are doubled; the
//! real dispatcher buffer/classify path, the real `channel_messages` store, the
//! real channel-participant mapping, and the real M1 attribution rendering all
//! run under test.
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Public/Multi-Participant-Sessions.md

use ah_bot_manager::{
    BotIdentity, Chat, ChatRoomBindingStore, Message, MessageEntity, MockTelegramApiClient,
    TelegramApiClient, Update, User,
};
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::HandlerReply;
use ah_rest_server::channel_inbound::test_handler::ScriptedHandler;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use std::sync::Arc;
use std::time::Duration;

fn user(id: i64, username: &str) -> User {
    User {
        id,
        is_bot: Some(false),
        username: Some(username.to_string()),
        first_name: Some(username.to_string()),
        last_name: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn e2e_group_buffer_rendered_with_per_sender_attribution() {
    let _ = tracing_subscriber::fmt::try_init();

    let mock = Arc::new(MockTelegramApiClient::new());
    mock.set_identity(BotIdentity {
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

    let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();

    // Pre-bind the group to a workspace so the dispatcher routes through the
    // buffer-classify-invoke path.
    let group_chat_id: i64 = -100987654;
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

    let (handler, mut seen_rx) = ScriptedHandler::new([Some(HandlerReply::text("ack"))]);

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

    // Three un-addressed messages from three distinct senders → all Buffer.
    let ambient = [
        (10_i64, "alice", "let's go with Postgres for the store"),
        (20_i64, "bob", "agreed, Postgres it is"),
        (30_i64, "carol", "and pin it to version 16"),
    ];
    for (i, (uid, username, text)) in ambient.iter().enumerate() {
        mock.push_update(Update {
            update_id: (i as i64) + 1,
            message: Some(Message {
                message_id: (i as i64) + 100,
                from: Some(user(*uid, username)),
                chat: Chat {
                    id: group_chat_id,
                    r#type: Some("group".to_string()),
                },
                date: 1700000000 + i as u64,
                text: Some(text.to_string()),
                entities: Vec::new(),
                reply_to_message: None,
            }),
        });
    }

    // The @bot question flips the classifier to Invoke.
    mock.push_update(Update {
        update_id: 100,
        message: Some(Message {
            message_id: 200,
            from: Some(user(10, "alice")),
            chat: Chat {
                id: group_chat_id,
                r#type: Some("group".to_string()),
            },
            date: 1700000999,
            text: Some("@AgentHarborBot what did the team just decide?".to_string()),
            entities: vec![MessageEntity {
                kind: "mention".to_string(),
                offset: 0,
                length: 15,
                user: None,
            }],
            reply_to_message: None,
        }),
    });

    // Wait for the handler to observe the invoke and capture its context.
    let recv = tokio::time::timeout(Duration::from_secs(10), seen_rx.recv())
        .await
        .expect("timed out waiting for the @bot invoke");
    let (inbound, ctx) = recv.expect("handler received the invoke");
    assert!(inbound.content.contains("what did the team just decide"));

    // The dispatcher assembled the buffered ambient messages into a run of
    // per-sender attributed lines.
    let buffer = ctx.ambient_buffer.expect("invoke context carries the rendered ambient buffer");

    // Each of the three un-addressed senders is individually attributed (not an
    // anonymous block). Un-addressed ambient chatter is framed untrusted, so
    // each renders as a `<participant_message from="…">` envelope.
    for username in ["alice", "bob", "carol"] {
        assert!(
            buffer.contains(&format!("from=\"{username}\"")),
            "buffer must attribute sender {username}; got:\n{buffer}"
        );
    }
    // All three decisions are present and in order.
    let a = buffer.find("Postgres for the store").expect("alice body");
    let b = buffer.find("Postgres it is").expect("bob body");
    let c = buffer.find("version 16").expect("carol body");
    assert!(
        a < b && b < c,
        "ambient messages render in chronological order"
    );

    // The invoking @bot message is NOT part of the ambient buffer (it is the
    // addressed message, delivered separately).
    assert!(
        !buffer.contains("what did the team just decide"),
        "the addressed invoking message is not part of the ambient buffer"
    );

    serve_handle.abort();
}
