// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS30: a chat-history search ranks from the FTS5 segment index
//! (`specs/Encrypted-Chat-History-Database.md` § "Dropping the blind indices
//! (SDS30)", "One ranking for chat-history and coding-session search",
//! approved 2026-12-03).
//!
//! - The plaintext filters apply first: a record they exclude is never
//!   decompressed.
//! - Only the hits returned are decompressed, for their snippet and turn.
//! - Every query word is verified by the index, as a word of the stemmed word
//!   table or, with `full-trigrams`, as a substring of the trigram table; a
//!   record missing one is not a hit, and without `full-trigrams` a
//!   substring-only word finds nothing.
//! - The score is the sum over the words of the record's best FTS5 `bm25()`:
//!   the title weighs 3, a substring-only match half; ties go to the most
//!   recently updated record, then the id.
//!
//! How "never decompressed" is observed: the test overwrites a record's
//! stored payload frame with bytes that do not decompress, so any read of it
//! fails the search.
//!
//! CRITICAL SAFETY: every record is an invented fixture in a temporary
//! directory and the key a fixed test constant. No mocks: a real SQLCipher
//! `history.sqlite`.

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryFilter, ChatOrigin, ChatRole,
    ChatSearchHit, ChatSearchQuery, ChatSurface, ChatTurn, UpsertChatSessionRequest,
};
use ah_local_db::history::{
    ChatSessionStore, Fts5HistoryStore, HistoryIndexFeatures, history_database_key,
};
use ah_vault_crypto::SymmetricKey;

const MASTER_KEY: [u8; 32] = [0x5a; 32];

/// The store over a new `history.sqlite` in `dir`, with `features` when given
/// (the default is the words and full-trigram tables).
async fn store(dir: &std::path::Path, features: Option<HistoryIndexFeatures>) -> Fts5HistoryStore {
    let store = Fts5HistoryStore::open(
        &dir.join("history.sqlite"),
        history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite");
    if let Some(features) = features {
        store.apply_index_features(features).await.expect("apply the index features");
    }
    store
}

/// An invented chat of `provider`, titled `title`, with one user turn per
/// entry of `turns`, last updated at `updated_at`.
fn chat(
    id: &str,
    provider: &str,
    title: &str,
    turns: &[&str],
    updated_at: &str,
) -> UpsertChatSessionRequest {
    UpsertChatSessionRequest {
        session_id: id.to_string(),
        provider: provider.to_string(),
        profile_name: "fixture-profile".to_string(),
        provider_conversation_id: Some(format!("conv-{id}")),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Cli,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-12-01T09:00:00Z".to_string(),
        updated_at: updated_at.to_string(),
        payload: ChatConversationPayload {
            title: title.to_string(),
            provider_url: None,
            model: None,
            turns: turns
                .iter()
                .enumerate()
                .map(|(index, content)| ChatTurn {
                    turn_index: u32::try_from(index).expect("few turns"),
                    role: ChatRole::User,
                    content: (*content).to_string(),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                })
                .collect(),
            extra_metadata: Default::default(),
        },
        source: None,
        account: None,
    }
}

async fn write(store: &Fts5HistoryStore, request: UpsertChatSessionRequest) {
    store.upsert_session(&request).await.expect("write a chat");
}

/// Make the stored payload of `id` undecodable, leaving its index rows.
async fn corrupt_payload(store: &Fts5HistoryStore, id: &str) {
    let changed = sqlx::query("UPDATE chat_sessions SET payload_frame = ? WHERE session_id = ?")
        .bind(vec![0xffu8; 16])
        .bind(id)
        .execute(store.pool())
        .await
        .expect("overwrite the payload frame")
        .rows_affected();
    assert_eq!(changed, 1, "{id} is stored");
}

async fn search(
    store: &Fts5HistoryStore,
    query: &str,
    limit: usize,
    provider: Option<&str>,
) -> Vec<ChatSearchHit> {
    ChatSessionStore::search(
        store,
        &ChatSearchQuery {
            query: query.to_string(),
            limit,
            provider: provider.map(str::to_string),
            ..Default::default()
        },
    )
    .await
    .expect("search")
}

fn ids(hits: &[ChatSearchHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.session_id.as_str()).collect()
}

const LATE: &str = "2026-12-01T12:00:00Z";
const EARLY: &str = "2026-12-01T10:00:00Z";

#[tokio::test]
async fn the_filters_apply_before_any_record_is_decompressed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    write(
        &store,
        chat("kept", "fixture-one", "Notes", &["the heron flew"], EARLY),
    )
    .await;
    write(
        &store,
        chat(
            "excluded",
            "fixture-two",
            "Notes",
            &["a heron landed"],
            LATE,
        ),
    )
    .await;
    corrupt_payload(&store, "excluded").await;

    let hits = search(&store, "heron", 10, Some("fixture-one")).await;
    assert_eq!(
        ids(&hits),
        ["kept"],
        "the provider filter excludes the other record unread"
    );
}

#[tokio::test]
async fn only_the_returned_hits_are_decompressed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    write(
        &store,
        chat(
            "titled",
            "fixture-one",
            "Pelican survey",
            &["counted the birds", "a pelican again"],
            EARLY,
        ),
    )
    .await;
    write(
        &store,
        chat("mentioned", "fixture-one", "Notes", &["one pelican"], LATE),
    )
    .await;
    corrupt_payload(&store, "mentioned").await;

    let hits = search(&store, "pelican", 1, None).await;
    assert_eq!(
        ids(&hits),
        ["titled"],
        "the title match ranks first and is the only one read"
    );
    assert_eq!(
        hits[0].matched_turn_index,
        Some(1),
        "the turn holding the word"
    );
    assert!(hits[0].snippet.contains("pelican"), "{:?}", hits[0].snippet);
    assert_eq!(hits[0].title, "Pelican survey");
}

#[tokio::test]
async fn a_record_missing_a_query_word_is_not_a_hit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    write(
        &store,
        chat(
            "both",
            "fixture-one",
            "Notes",
            &["walrus", "and a puffin"],
            EARLY,
        ),
    )
    .await;
    write(
        &store,
        chat("one", "fixture-one", "Notes", &["walrus only"], LATE),
    )
    .await;

    assert_eq!(
        ids(&search(&store, "walrus puffin", 10, None).await),
        ["both"]
    );
}

#[tokio::test]
async fn the_title_weighs_more_than_the_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    // The same words, the query word once: in the title of one, in the body
    // of the other, which is the more recent.
    write(
        &store,
        chat(
            "in-title",
            "fixture-one",
            "Ocelot",
            &["notes from the trip"],
            EARLY,
        ),
    )
    .await;
    write(
        &store,
        chat(
            "in-body",
            "fixture-one",
            "Notes",
            &["ocelot from the trip"],
            LATE,
        ),
    )
    .await;

    let hits = search(&store, "ocelot", 10, None).await;
    assert_eq!(ids(&hits), ["in-title", "in-body"]);
    assert!(hits[1].bm25_score > 0.0, "a score is positive: {hits:?}");
    assert!(hits[0].bm25_score > hits[1].bm25_score, "{hits:?}");
}

#[tokio::test]
async fn a_substring_only_match_ranks_after_a_word_match() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    // "graph" is a word of one record and only a substring of the other's
    // "paragraphs", which is the more recent.
    write(
        &store,
        chat("word", "fixture-one", "Notes", &["draw the graph"], EARLY),
    )
    .await;
    write(
        &store,
        chat(
            "substring",
            "fixture-one",
            "Notes",
            &["two paragraphs here"],
            LATE,
        ),
    )
    .await;

    let hits = search(&store, "graph", 10, None).await;
    assert_eq!(ids(&hits), ["word", "substring"]);
    assert!(hits[1].bm25_score > 0.0, "{hits:?}");
    assert_eq!(
        hits[1].matched_turn_index,
        Some(0),
        "the turn holding the substring"
    );
}

#[tokio::test]
async fn without_full_trigrams_a_substring_only_word_finds_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), Some(HistoryIndexFeatures::WORDS_ONLY)).await;
    write(
        &store,
        chat("word", "fixture-one", "Notes", &["draw the graph"], EARLY),
    )
    .await;
    write(
        &store,
        chat(
            "substring",
            "fixture-one",
            "Notes",
            &["two paragraphs here"],
            LATE,
        ),
    )
    .await;

    assert_eq!(ids(&search(&store, "graph", 10, None).await), ["word"]);
}

#[tokio::test]
async fn ties_go_to_the_most_recent_record_then_the_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    for (id, updated_at) in [("tie-b", EARLY), ("tie-a", EARLY), ("tie-newest", LATE)] {
        write(
            &store,
            chat(
                id,
                "fixture-one",
                "Notes",
                &["an albatross passed"],
                updated_at,
            ),
        )
        .await;
    }

    let hits = search(&store, "albatross", 10, None).await;
    assert_eq!(ids(&hits), ["tie-newest", "tie-a", "tie-b"]);
    assert_eq!(
        hits[0].bm25_score, hits[2].bm25_score,
        "equal records score equally"
    );
}

/// The structured search (`ah chat-history search`'s) ranks the same way:
/// its column filters apply before any record is read, and only the hits it
/// returns are decompressed.
#[tokio::test]
async fn the_structured_search_ranks_from_the_index_too() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path(), None).await;
    write(
        &store,
        chat(
            "titled",
            "fixture-one",
            "Gannet colony",
            &["a gannet dived"],
            EARLY,
        ),
    )
    .await;
    write(
        &store,
        chat("mentioned", "fixture-one", "Notes", &["one gannet"], LATE),
    )
    .await;
    write(
        &store,
        chat(
            "excluded",
            "fixture-two",
            "Gannet",
            &["gannet gannet"],
            LATE,
        ),
    )
    .await;
    corrupt_payload(&store, "mentioned").await;
    corrupt_payload(&store, "excluded").await;

    let filter = ChatHistoryFilter {
        providers: vec!["fixture-one".to_string()],
        ..Default::default()
    };
    let hits = ChatSessionStore::search_sessions_structured(&store, "gannet", &filter, 1)
        .await
        .expect("structured search");
    let ids: Vec<&str> = hits.iter().map(|hit| hit.hit.session_id.as_str()).collect();
    assert_eq!(ids, ["titled"]);
    assert_eq!(hits[0].hit.matched_turn_index, Some(0));
    assert!(hits[0].hit.bm25_score > 0.0);
}
