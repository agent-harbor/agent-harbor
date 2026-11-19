// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS12 verification: coding sessions in the unified history store.
//!
//! Both tests exercise the real path end to end, with no mocks and no
//! hand-faked database rows: a real `.ahr` recording is written with the real
//! recorder (`ah_recorder::writer::AhrWriter`, the same record types the live
//! recorder emits), the real SDS12 production code
//! (`ah_rest_server::coding_history`) extracts its transcript and writes it to
//! a real page-encrypted SQLCipher `history.sqlite`
//! (`ah_local_db::history::Fts5HistoryStore`, the unified store SDS3 landed),
//! and the real FTS5 search finds it. Every identity and body is an invented
//! fixture; the store files live under `tempfile::tempdir()`, so no real daemon
//! database, key store or `$HOME` is touched.

use std::path::Path;

use ah_local_db::SymmetricKey;
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{Fts5HistoryStore, HistoryFilter, SearchOutcome, Unfiltered};
use ah_recorder::coding_transcript::CodingSessionMeta;
use ah_recorder::format::{
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE, RecAgentEvent,
    Record,
};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{
    SessionEvent, SessionThoughtEvent, SessionToolStatus, SessionToolUseEvent,
    SessionUserInputEvent,
};
use ah_rest_server::coding_history::{ImportOutcome, import_recordings, index_coding_session};

/// An invented history key for the page-encrypted `history.sqlite`.
const HISTORY_KEY: [u8; 32] = [0x2C; 32];

/// One recorded agent event, JSON-encoded exactly as the live recorder writes
/// a `SessionEvent` into a `RecAgentEvent` payload.
fn agent_event(ts_ns: u64, event_idx: u32, tag: u8, event: &SessionEvent) -> Record {
    Record::AgentEvent(RecAgentEvent::new(
        ts_ns,
        event_idx,
        tag,
        serde_json::to_vec(event).expect("serialize session event"),
    ))
}

/// Write a real recording of a user prompt, an agent thought and a tool call
/// to `<recordings_dir>/<session_id>/events.ahr`. `marker` is a unique word
/// planted in the user prompt so a search can find exactly this session.
fn write_recording(recordings_dir: &Path, session_id: &str, marker: &str) {
    let session_dir = recordings_dir.join(session_id);
    std::fs::create_dir_all(&session_dir).expect("create session dir");
    let path = session_dir.join("events.ahr");
    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create recording");
    writer
        .append_record(agent_event(
            1_000_000_000,
            0,
            EVENT_TAG_USER_MESSAGE,
            &SessionEvent::UserInput(SessionUserInputEvent {
                content: format!("please {marker} the login handler").into_bytes(),
                input_type: b"text".to_vec(),
                user_id: None,
                user_name: None,
                timestamp: 1,
            }),
        ))
        .expect("user event");
    writer
        .append_record(agent_event(
            2_000_000_000,
            1,
            EVENT_TAG_AGENT_MESSAGE,
            &SessionEvent::Thought(SessionThoughtEvent {
                thought: b"I will inspect the handler and then edit it.".to_vec(),
                reasoning: None,
                timestamp: 2,
            }),
        ))
        .expect("thought event");
    writer
        .append_record(agent_event(
            3_000_000_000,
            2,
            EVENT_TAG_TOOL_EXECUTION,
            &SessionEvent::ToolUse(SessionToolUseEvent {
                tool_name: b"Bash".to_vec(),
                tool_args: br#"{"command":"cargo build"}"#.to_vec(),
                tool_execution_id: b"call-1".to_vec(),
                status: SessionToolStatus::Started,
                timestamp: 3,
            }),
        ))
        .expect("tool event");
    writer.finalize().expect("finalize recording");
}

/// A chat (`llm-chat-history`) conversation carrying `marker`, built directly
/// in the conversation model so it coexists with coding sessions in the store.
fn chat_transcript(id: &str, marker: &str) -> ConversationTranscript {
    ConversationTranscript {
        conversation: Conversation {
            id: id.to_string(),
            source: LLM_CHAT_HISTORY_SOURCE.to_string(),
            // A provider without accounts: a backfill provider's chat must
            // carry its account key (Chat-History-Sync-State.md §4.4
            // invariant 1), which this store enforces as the SDS8 store does
            // since its own sources are chat-session records (SDS3 step 2).
            partition: Some("local:fixture.ada@example.invalid".to_string()),
            platform: "local".to_string(),
            platform_conversation_id: Some(id.to_string()),
            unit: ConversationUnit::BoundedThread,
            title: "weekend plans".to_string(),
            participants: vec![
                "fixture.ada@example.invalid".to_string(),
                "local".to_string(),
            ],
            first_activity: Some("2026-10-25T08:00:00.000Z".to_string()),
            last_activity: Some("2026-10-25T09:00:00.000Z".to_string()),
            message_count: 1,
            url: None,
        },
        messages: vec![HistoryMessage {
            message: InboundMessage {
                channel_type: "local".to_string(),
                platform_message_id: "0".to_string(),
                platform_chat_id: id.to_string(),
                platform_user_id: "fixture.ada@example.invalid".to_string(),
                author_display: None,
                body: format!("let us {marker} a picnic on saturday"),
                timestamp: 1_792_483_200,
                thread_ref: None,
            },
            role: HistoryAuthorRole::SelfUser,
            platform_time: None,
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        }],
    }
}

async fn open_store(path: &Path) -> Fts5HistoryStore {
    Fts5HistoryStore::open(path, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open history.sqlite")
}

/// Search the whole store (both history sources) for `raw`. An empty source
/// filter admits nothing, so the two model sources are listed explicitly.
async fn search_all(store: &Fts5HistoryStore, raw: &str) -> SearchOutcome {
    let query = HistoryQuery::parse(raw).expect("parse query");
    let filter = HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE, LLM_CHAT_HISTORY_SOURCE]);
    store.search(&query, &filter, 20, &Unfiltered).await.expect("search")
}

fn hit_ids(outcome: &SearchOutcome) -> Vec<String> {
    outcome.hits.iter().map(|hit| hit.conversation.id.clone()).collect()
}

/// A recorded test session, indexed at session end, appears in the unified
/// history store with kind `coding` and is found by a word from its
/// transcript. A chat coexists: both are searchable, and the
/// `session-history` source discriminator separates them.
#[tokio::test]
async fn test_coding_session_indexed_at_session_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recordings = dir.path().join("recordings");
    // A word unique to the coding transcript (its user prompt).
    write_recording(&recordings, "sess-coding-1", "untangle");
    let store = open_store(&dir.path().join("history.sqlite")).await;

    // A chat is already in the unified store, so coding sessions and chats
    // coexist (the SDS12 "alongside chats" requirement).
    store
        .upsert_transcript(&chat_transcript("chat-1", "arrange"))
        .await
        .expect("chat upsert");

    // The "at session end" path: the daemon knows the task's metadata.
    let meta = CodingSessionMeta {
        session_id: "sess-coding-1".to_string(),
        title: Some("fix the login handler".to_string()),
        agent: Some("claude-code".to_string()),
        workspace: Some("/work/demo".to_string()),
        created_at: None,
        updated_at: None,
    };
    index_coding_session(
        &store,
        &recordings.join("sess-coding-1/events.ahr"),
        None,
        &meta,
    )
    .await
    .expect("index coding session at end");

    // The coding session is stored as a `session-history` conversation — the
    // real store discriminator, not a cosmetic string.
    let transcript = store
        .transcript("sess-coding-1")
        .await
        .expect("read")
        .expect("coding session present");
    assert_eq!(transcript.conversation.source, SESSION_HISTORY_SOURCE);
    assert_eq!(transcript.conversation.platform, "claude-code");
    assert_eq!(transcript.conversation.title, "fix the login handler");
    assert_eq!(transcript.conversation.partition, None);
    // Its transcript carries the recorded turns (user prompt, thought, tool).
    assert!(
        transcript.messages.len() >= 3,
        "all recorded turns are indexed"
    );

    // Found by a word from its transcript (the required assertion).
    let coding_hits = search_all(&store, "untangle").await;
    assert_eq!(
        hit_ids(&coding_hits),
        vec!["sess-coding-1".to_string()],
        "the coding session is found by a word from its transcript"
    );

    // The chat is still searchable, so both coexist and are both found.
    let chat_hits = search_all(&store, "arrange").await;
    assert_eq!(
        hit_ids(&chat_hits),
        vec!["chat-1".to_string()],
        "the chat still searches"
    );

    // The `session-history` source discriminator separates them: a search
    // narrowed to coding sessions finds the coding session and never the chat.
    let query = HistoryQuery::parse("handler").expect("parse");
    let coding_only = store
        .search(
            &query,
            &HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE]),
            20,
            &Unfiltered,
        )
        .await
        .expect("source-filtered search");
    assert_eq!(
        hit_ids(&coding_only),
        vec!["sess-coding-1".to_string()],
        "a session-history search returns the coding session only"
    );
    // And a chat-only search never returns the coding session.
    let chat_only = store
        .search(
            &HistoryQuery::parse("picnic").expect("parse"),
            &HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE]),
            20,
            &Unfiltered,
        )
        .await
        .expect("chat-filtered search");
    assert_eq!(hit_ids(&chat_only), vec!["chat-1".to_string()]);
}

/// A one-time import of a directory of recordings adds each session once and is
/// idempotent: running it twice keeps exactly one copy of each.
#[tokio::test]
async fn test_existing_recordings_imported_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recordings = dir.path().join("recordings");
    // Three recorded sessions, each with a unique transcript word.
    write_recording(&recordings, "sess-a", "quokka");
    write_recording(&recordings, "sess-b", "pangolin");
    write_recording(&recordings, "sess-c", "axolotl");
    // A directory with no events.ahr is not a session and must be ignored.
    std::fs::create_dir_all(recordings.join("not-a-session")).expect("stray dir");

    let store = open_store(&dir.path().join("history.sqlite")).await;

    // First import: every session is added exactly once.
    let first = import_recordings(&store, &recordings, None).await.expect("first import");
    assert_eq!(
        first,
        ImportOutcome {
            added: 3,
            skipped: 0,
            failed: 0
        },
        "the first import adds each recorded session once"
    );
    assert_eq!(store.conversation_count().await.expect("count"), 3);

    // Every imported session is a coding session found by its own word.
    for (id, word) in [
        ("sess-a", "quokka"),
        ("sess-b", "pangolin"),
        ("sess-c", "axolotl"),
    ] {
        let hits = search_all(&store, word).await;
        assert_eq!(hit_ids(&hits), vec![id.to_string()], "{id} found by {word}");
        let transcript = store.transcript(id).await.expect("read").expect("present");
        assert_eq!(transcript.conversation.source, SESSION_HISTORY_SOURCE);
    }

    // Second import: idempotent. Nothing is added; each session is skipped;
    // the store still holds exactly one copy of each.
    let second = import_recordings(&store, &recordings, None).await.expect("second import");
    assert_eq!(
        second,
        ImportOutcome {
            added: 0,
            skipped: 3,
            failed: 0
        },
        "re-running the import adds nothing and skips every session"
    );
    assert_eq!(
        store.conversation_count().await.expect("count"),
        3,
        "the store keeps exactly one copy of each session"
    );
    // The ids are unchanged (no duplicates minted).
    let mut ids = store.conversation_ids().await.expect("ids");
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "sess-a".to_string(),
            "sess-b".to_string(),
            "sess-c".to_string()
        ]
    );
}
