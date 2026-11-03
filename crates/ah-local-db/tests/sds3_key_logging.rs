// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: the history key never reaches a log when `Fts5HistoryStore` opens and
//! keys `history.sqlite`.
//!
//! The store keys every connection with `key_connection`, whose `PRAGMA key`
//! text contains the key; the keyed pool must have statement logging off
//! (`keyed_any_connect_options`) so SQLx never logs that text. A global
//! capturing tracing subscriber records every event of the process (sqlx-sqlite
//! emits its `sqlx::query` events on a worker thread, so the subscriber is
//! global, not thread-local), and the key hex must appear in none of them. A
//! manual probe event proves the capture is live, so the absence of the key is
//! not a dead subscriber. No mocks beyond that subscriber; the store runs on a
//! real SQLCipher file. The key is an invented fixture.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{Fts5HistoryStore, HistoryFilter, Unfiltered};
use ah_vault_crypto::SymmetricKey;
use tracing_subscriber::layer::SubscriberExt as _;

const HISTORY_KEY: [u8; 32] = [0xAB; 32];

fn captured_events() -> Arc<Mutex<Vec<String>>> {
    static EVENTS: OnceLock<Arc<Mutex<Vec<String>>>> = OnceLock::new();
    EVENTS
        .get_or_init(|| {
            let events = Arc::new(Mutex::new(Vec::new()));
            let subscriber = tracing_subscriber::registry().with(CaptureLayer(events.clone()));
            tracing::subscriber::set_global_default(subscriber)
                .expect("install the capturing subscriber");
            events
        })
        .clone()
}

struct CaptureLayer(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut rendered = format!("{}:", event.metadata().target());
        event.record(&mut FieldRenderer(&mut rendered));
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(rendered);
    }
}

struct FieldRenderer<'a>(&'a mut String);

impl tracing::field::Visit for FieldRenderer<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let _ = write!(self.0, " {}={value}", field.name());
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

fn convo() -> ConversationTranscript {
    ConversationTranscript {
        conversation: Conversation {
            id: "slack:C0GEN/2026-10-20".to_string(),
            source: MESSAGES_SOURCE.to_string(),
            partition: Some("slack:T0FIXTURE.U0FIXTURE".to_string()),
            platform: "slack".to_string(),
            platform_conversation_id: Some("C0GEN/2026-10-20".to_string()),
            unit: ConversationUnit::SlidingWindow,
            title: "heron notes".to_string(),
            participants: vec!["Fixture Ada".to_string()],
            first_activity: Some("2026-10-25T08:00:00.000Z".to_string()),
            last_activity: Some("2026-10-25T09:00:00.000Z".to_string()),
            message_count: 1,
            url: None,
        },
        messages: vec![HistoryMessage {
            message: InboundMessage {
                channel_type: "slack".to_string(),
                platform_message_id: "1.0".to_string(),
                platform_chat_id: "C0GEN".to_string(),
                platform_user_id: "U0ADA".to_string(),
                author_display: Some("Fixture Ada".to_string()),
                body: "the grey heron stalks a fish".to_string(),
                timestamp: 1_792_483_200,
                thread_ref: None,
            },
            role: HistoryAuthorRole::OtherHuman,
            platform_time: None,
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        }],
    }
}

#[tokio::test]
async fn test_history_key_never_reaches_statement_logs() {
    let events = captured_events();
    let dir = tempfile::tempdir().expect("tempdir");

    let store = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect("open keyed store");
    store.upsert_transcript(&convo()).await.expect("upsert");
    let query = HistoryQuery::parse("heron").expect("parse");
    let outcome = store
        .search(
            &query,
            &HistoryFilter::of_sources(&[MESSAGES_SOURCE]),
            20,
            &Unfiltered,
        )
        .await
        .expect("search");
    assert_eq!(outcome.hits.len(), 1, "the search ran");

    // Prove the capture is live.
    tracing::info!("sds3 key-logging probe");

    let captured = events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        captured.iter().any(|event| event.contains("sds3 key-logging probe")),
        "the capturing subscriber recorded no events; the check would be vacuous"
    );
    let lower = hex::encode(HISTORY_KEY);
    let upper = lower.to_uppercase();
    let leaks = captured
        .iter()
        .filter(|event| event.contains(&lower) || event.contains(&upper))
        .count();
    assert_eq!(leaks, 0, "the history key must appear in no tracing event");
}
