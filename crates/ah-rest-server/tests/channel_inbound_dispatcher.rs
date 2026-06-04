// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! L1 unit tests for `ChannelInboundDispatcher`.
//!
//! Drives the dispatcher with fakes:
//!
//! * a fake `CommunicationChannel` that publishes scripted `InboundMessage`s
//!   to a Tokio mpsc and captures every routed reply,
//! * a `ScriptedHandler` (from `test_handler`) that returns pre-queued
//!   `HandlerReply`s,
//! * a real in-memory SQLite for the `channel_messages` table.
//!
//! Asserts the contract documented in `crates/ah-rest-server/src/channel_inbound.rs`:
//! authorization gate, persistence of both directions, 30-min idle session
//! boundary, conversation_id round-trip, and graceful drop when the handler
//! returns `None`.

use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelRouter, ChannelStatus,
    CommunicationChannel, ConversationContext, InboundMessage, MessageId,
};
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageFilter, ChannelMessageStore, Database, TenantContext,
    TenantId,
};
use ah_rest_server::channel_inbound::{
    ChannelInboundDispatcher, HandlerReply, dispatcher_from_state, test_handler::ScriptedHandler,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Fake channel
// ---------------------------------------------------------------------------

/// A `CommunicationChannel` that publishes scripted inbound messages via an
/// `mpsc::Receiver` and records every outbound `ChannelMessage` it
/// receives via `send()`.
struct FakeChannel {
    channel_type: String,
    rx: Mutex<Option<mpsc::Receiver<InboundMessage>>>,
    sent: Arc<Mutex<Vec<ChannelMessage>>>,
}

impl FakeChannel {
    fn new(channel_type: &str) -> (Arc<Self>, mpsc::Sender<InboundMessage>) {
        let (tx, rx) = mpsc::channel(16);
        let channel = Arc::new(Self {
            channel_type: channel_type.to_string(),
            rx: Mutex::new(Some(rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        });
        (channel, tx)
    }

    fn sent_messages(&self) -> Vec<ChannelMessage> {
        self.sent.lock().unwrap().clone()
    }
}

impl CommunicationChannel for FakeChannel {
    fn channel_type(&self) -> &str {
        &self.channel_type
    }
    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities::default()
    }
    fn status(&self) -> ChannelStatus {
        ChannelStatus::Connected
    }
    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        self.sent.lock().unwrap().push(message.clone());
        Ok(message.id.clone())
    }
    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.rx.lock().unwrap().take()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn registration_with_chat(chat_id: &str) -> ChannelRegistration {
    let mut config = HashMap::new();
    config.insert("chat_id".to_string(), chat_id.to_string());
    ChannelRegistration {
        channel_type: "fake".to_string(),
        config,
        registered_at: chrono::Utc::now().to_rfc3339(),
    }
}

fn registry_with(channel_type: &str, registration: ChannelRegistration) -> ChannelRegistry {
    let mut registry = ChannelRegistry::default();
    registry.channels.insert(channel_type.to_string(), registration);
    registry
}

fn inbound(channel: &str, chat_id: &str, message_id: &str, text: &str, ts: u64) -> InboundMessage {
    InboundMessage {
        content: text.to_string(),
        sender: "alice".to_string(),
        platform_user_id: Some("1001".to_string()),
        channel_type: channel.to_string(),
        conversation: Some(ConversationContext {
            conversation_id: chat_id.to_string(),
            thread_id: Some(message_id.to_string()),
            channel_type: channel.to_string(),
            reply_to: None,
            chat_kind: None,
        }),
        timestamp: ts,
        mentions: Vec::new(),
        reply_to: None,
    }
}

fn tenant() -> TenantContext {
    TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap())
}

async fn build_setup(
    chat_id: &str,
) -> (
    Arc<Database>,
    Arc<FakeChannel>,
    mpsc::Sender<InboundMessage>,
    ChannelInboundDispatcher,
    mpsc::UnboundedReceiver<(
        InboundMessage,
        ah_rest_server::channel_inbound::HandlerContext,
    )>,
) {
    let db = Arc::new(Database::open_in_memory().await.unwrap());
    let (fake, tx) = FakeChannel::new("fake");
    let router = Arc::new(ChannelRouter::new(vec![Box::new(FakeChannelDelegate(
        fake.clone(),
    ))]));
    let registry = registry_with("fake", registration_with_chat(chat_id));
    let (handler, seen_rx) = ScriptedHandler::new([Some(HandlerReply::text("Acked"))]);
    let dispatcher = ChannelInboundDispatcher::new(db.clone(), router, registry, tenant(), handler);
    (db, fake, tx, dispatcher, seen_rx)
}

/// Wrap an `Arc<FakeChannel>` so `ChannelRouter::new` can take ownership.
/// `Arc<dyn CommunicationChannel>` would also work, but the router takes
/// `Box<dyn …>` so we delegate through a thin wrapper that holds the Arc.
struct FakeChannelDelegate(Arc<FakeChannel>);

impl CommunicationChannel for FakeChannelDelegate {
    fn channel_type(&self) -> &str {
        self.0.channel_type()
    }
    fn capabilities(&self) -> ChannelCapabilities {
        self.0.capabilities()
    }
    fn status(&self) -> ChannelStatus {
        self.0.status()
    }
    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        self.0.send(message)
    }
    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.0.subscribe()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn persists_inbound_and_routes_outbound_with_thread_id() {
    let (db, fake, _tx, dispatcher, _seen) = build_setup("42").await;

    let now = chrono::Utc::now().timestamp() as u64;
    dispatcher
        .handle_one(inbound("fake", "42", "777", "hello agent", now))
        .await
        .unwrap();

    // Inbound + outbound rows landed in DB, both with the same session id.
    let tenant_ctx = tenant();
    let store = ChannelMessageStore::new(db.pool(), &tenant_ctx);
    let rows = store.list(&ChannelMessageFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 2, "expected one inbound + one outbound row");
    assert_eq!(rows[0].direction, ChannelMessageDirection::Inbound);
    assert_eq!(rows[0].content, "hello agent");
    assert_eq!(rows[0].external_message_id.as_deref(), Some("777"));
    assert_eq!(rows[1].direction, ChannelMessageDirection::Outbound);
    assert_eq!(rows[1].content, "Acked");
    assert_eq!(rows[0].session_id, rows[1].session_id);

    // The outbound reply was routed through the channel router.
    let sent = fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].content, "Acked");
    let ctx = sent[0].conversation.as_ref().unwrap();
    assert_eq!(ctx.conversation_id, "42");
    assert_eq!(ctx.thread_id.as_deref(), Some("777"));
}

#[tokio::test(flavor = "multi_thread")]
async fn gates_out_unauthorized_chat_id() {
    let (db, fake, _tx, dispatcher, _seen) = build_setup("42").await;

    let now = chrono::Utc::now().timestamp() as u64;
    dispatcher
        .handle_one(inbound("fake", "999", "1", "from a stranger", now))
        .await
        .unwrap();

    let tenant_ctx = tenant();
    let store = ChannelMessageStore::new(db.pool(), &tenant_ctx);
    let rows = store.list(&ChannelMessageFilter::default()).await.unwrap();
    assert!(rows.is_empty(), "stranger messages must not be persisted");
    assert!(
        fake.sent_messages().is_empty(),
        "no outbound reply when unauthorized"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reuses_session_within_idle_window() {
    let db = Arc::new(Database::open_in_memory().await.unwrap());
    let (fake, _tx) = FakeChannel::new("fake");
    let router = Arc::new(ChannelRouter::new(vec![Box::new(FakeChannelDelegate(
        fake.clone(),
    ))]));
    let registry = registry_with("fake", registration_with_chat("42"));
    let (handler, _seen) = ScriptedHandler::new([
        Some(HandlerReply::text("first")),
        Some(HandlerReply::text("second")),
    ]);
    let dispatcher = ChannelInboundDispatcher::new(db.clone(), router, registry, tenant(), handler)
        .with_idle_window(Duration::from_secs(3600));

    let now = chrono::Utc::now().timestamp() as u64;
    dispatcher.handle_one(inbound("fake", "42", "1", "first", now)).await.unwrap();
    dispatcher
        .handle_one(inbound("fake", "42", "2", "second", now + 60))
        .await
        .unwrap();

    let tenant_ctx = tenant();
    let rows = ChannelMessageStore::new(db.pool(), &tenant_ctx)
        .list(&ChannelMessageFilter::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    let session_ids: Vec<&str> = rows.iter().filter_map(|r| r.session_id.as_deref()).collect();
    assert!(
        session_ids.windows(2).all(|w| w[0] == w[1]),
        "all 4 rows should share one session id, got {:?}",
        session_ids
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_new_session_after_idle_gap() {
    let db = Arc::new(Database::open_in_memory().await.unwrap());
    let (fake, _tx) = FakeChannel::new("fake");
    let router = Arc::new(ChannelRouter::new(vec![Box::new(FakeChannelDelegate(
        fake.clone(),
    ))]));
    let registry = registry_with("fake", registration_with_chat("42"));
    let (handler, _seen) = ScriptedHandler::new([
        Some(HandlerReply::text("first")),
        Some(HandlerReply::text("second")),
    ]);
    let dispatcher = ChannelInboundDispatcher::new(db.clone(), router, registry, tenant(), handler)
        .with_idle_window(Duration::from_secs(1));

    // First message at t=0.
    dispatcher
        .handle_one(inbound(
            "fake",
            "42",
            "1",
            "first",
            chrono::Utc::now().timestamp() as u64,
        ))
        .await
        .unwrap();

    // Wait past the (tiny) idle window.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Second message comes after the gap.
    dispatcher
        .handle_one(inbound(
            "fake",
            "42",
            "2",
            "second",
            chrono::Utc::now().timestamp() as u64,
        ))
        .await
        .unwrap();

    let tenant_ctx = tenant();
    let rows = ChannelMessageStore::new(db.pool(), &tenant_ctx)
        .list(&ChannelMessageFilter::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    let s1 = rows[0].session_id.clone().unwrap();
    let s2 = rows[2].session_id.clone().unwrap();
    assert_ne!(s1, s2, "expected fresh session id after idle gap");
}

#[tokio::test(flavor = "multi_thread")]
async fn handler_returning_none_persists_inbound_only() {
    let db = Arc::new(Database::open_in_memory().await.unwrap());
    let (fake, _tx) = FakeChannel::new("fake");
    let router = Arc::new(ChannelRouter::new(vec![Box::new(FakeChannelDelegate(
        fake.clone(),
    ))]));
    let registry = registry_with("fake", registration_with_chat("42"));
    let (handler, _seen) = ScriptedHandler::new([None]);
    let dispatcher = ChannelInboundDispatcher::new(db.clone(), router, registry, tenant(), handler);

    let now = chrono::Utc::now().timestamp() as u64;
    dispatcher.handle_one(inbound("fake", "42", "1", "hi", now)).await.unwrap();

    let tenant_ctx = tenant();
    let rows = ChannelMessageStore::new(db.pool(), &tenant_ctx)
        .list(&ChannelMessageFilter::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].direction, ChannelMessageDirection::Inbound);
    assert!(
        fake.sent_messages().is_empty(),
        "handler returning None must not route any outbound reply"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_registry_yields_no_dispatcher() {
    let db = Arc::new(Database::open_in_memory().await.unwrap());
    let router = Arc::new(ChannelRouter::cli_only());
    let (handler, _seen) = ScriptedHandler::new([]);
    let dispatcher =
        dispatcher_from_state(db, router, ChannelRegistry::default(), tenant(), handler);
    assert!(
        dispatcher.is_none(),
        "no channels registered → no dispatcher"
    );
}
