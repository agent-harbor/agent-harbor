// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: the page-encrypted `history.sqlite` store (`Fts5HistoryStore`) against
//! real SQLCipher files in temporary directories, and its equivalence with the
//! SDS8 blind-index store (`EncryptedHistoryStore`).
//!
//! No mocks. Both stores are opened over real SQLite files; the new store is
//! keyed with SQLCipher. Every identity, body and secret is an invented
//! fixture (`fixture.*@example.invalid`, `fixture-secret-*`); no migration or
//! test ever touches a real user database, the real keyring or the real HOME.
//! The corpus is fed to the new store as it is read back out of the SDS8 store,
//! so both stores hold the same conversations under the same ids — the only
//! difference under test is the narrowing layer (on-disk FTS5 vs the blind
//! index), the ranking function being shared.

use ah_local_db::chat_history::EncryptedChatHistoryStore;
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    EncryptedHistoryStore, Fts5HistoryStore, HistoryFilter, HistoryStore, SyncAccount, SyncPage,
    Unfiltered,
};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;

const MASTER_KEY: [u8; 32] = [0x5D; 32];
const HISTORY_KEY: [u8; 32] = [0x11; 32];

fn account() -> SyncAccount {
    SyncAccount {
        platform: "slack".to_string(),
        account_id: "T0FIXTURE.U0FIXTURE".to_string(),
        label: Some("fixture.ada@example.invalid".to_string()),
    }
}

/// One invented Slack channel-day conversation with a single message body.
fn convo(day: &str, title: &str, body: &str) -> ConversationTranscript {
    let account = account();
    ConversationTranscript {
        conversation: Conversation {
            id: format!("slack:C0GEN/{day}"),
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            platform: "slack".to_string(),
            platform_conversation_id: Some(format!("C0GEN/{day}")),
            unit: ConversationUnit::SlidingWindow,
            title: title.to_string(),
            participants: vec!["Fixture Ada".to_string()],
            // Identical activity across the corpus so the recency factor is
            // uniform and ranking is decided by bm25 alone.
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
                body: body.to_string(),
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

/// The invented corpus. Chosen so word, prefix and substring queries each have
/// an unambiguous expected ranking.
fn corpus() -> Vec<ConversationTranscript> {
    vec![
        convo(
            "2026-10-20",
            "heron wading notes",
            "the grey heron stalks a fish",
        ),
        convo(
            "2026-10-21",
            "sparrow diary",
            "a small sparrow near the heron pond",
        ),
        convo(
            "2026-10-22",
            "lantern festival",
            "bright lanterns over the river",
        ),
        convo(
            "2026-10-23",
            "database migration plan",
            "migrate the sqlite database tonight",
        ),
        convo(
            "2026-10-24",
            "quiet morning",
            "nothing noteworthy happened at all",
        ),
    ]
}

fn messages_filter() -> HistoryFilter {
    HistoryFilter::of_sources(&[MESSAGES_SOURCE])
}

/// Populate a legacy store with the corpus, returning it.
async fn populate_legacy(path: &std::path::Path) -> EncryptedHistoryStore {
    let db = Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite fixture");
    let inner = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat-history store");
    let legacy = EncryptedHistoryStore::new(inner);
    let account = account();
    legacy
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            account: Some(account),
            conversations: corpus(),
            position: Some("p1".to_string()),
            complete: true,
        })
        .await
        .expect("write the corpus");
    legacy
}

/// Copy every conversation the legacy store holds into a fresh new store, as
/// the migration does, so both hold the same conversations under the same ids.
async fn mirror_into_new(
    legacy: &EncryptedHistoryStore,
    path: &std::path::Path,
) -> Fts5HistoryStore {
    let new = Fts5HistoryStore::open(path, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open history.sqlite");
    let filter = messages_filter();
    for conversation in legacy.conversations(&filter, 100).await.expect("list legacy") {
        let transcript = legacy
            .transcript(&conversation.id, &filter)
            .await
            .expect("read")
            .expect("present");
        new.upsert_transcript(&transcript).await.expect("upsert into new store");
    }
    new
}

fn hit_ids(outcome: &ah_local_db::history::SearchOutcome) -> Vec<String> {
    outcome.hits.iter().map(|hit| hit.conversation.id.clone()).collect()
}

/// The store-minted id of the conversation with `title` (adapter sources mint
/// opaque `msg-…` ids, so a test resolves ids by title, not by input id).
async fn id_by_title(store: &Fts5HistoryStore, title: &str) -> String {
    store
        .conversations(&messages_filter(), 100)
        .await
        .expect("list")
        .into_iter()
        .find(|conversation| conversation.title == title)
        .unwrap_or_else(|| panic!("no conversation titled {title:?}"))
        .id
}

/// The required SDS3 verification test: for a fixed corpus, the on-disk FTS5
/// search returns the same top results as the SDS8 blind-index implementation
/// for word, prefix and substring queries.
#[tokio::test]
async fn test_history_store_fts5_search_matches_previous_blind_index_results() {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy = populate_legacy(&dir.path().join("daemon.sqlite")).await;
    let new = mirror_into_new(&legacy, &dir.path().join("history.sqlite")).await;

    let filter = messages_filter();
    for raw in ["heron", "lant*", "igrat", "database", "sparrow heron"] {
        let query = HistoryQuery::parse(raw).expect("parse query");
        let previous = legacy
            .search(&query, &filter, 20, &Unfiltered)
            .await
            .expect("blind-index search");
        let fts5 = new.search(&query, &filter, 20, &Unfiltered).await.expect("fts5 search");
        assert_eq!(
            hit_ids(&fts5),
            hit_ids(&previous),
            "query {raw:?}: FTS5 results must match the blind index"
        );
        assert!(
            !previous.hits.is_empty(),
            "query {raw:?} should match something"
        );
    }
}

/// bm25() with the title weight: a title hit outranks a body-only hit for the
/// same term, and substring and prefix queries rank their matches.
#[tokio::test]
async fn fts5_ranks_title_hits_above_body_hits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy = populate_legacy(&dir.path().join("daemon.sqlite")).await;
    let new = mirror_into_new(&legacy, &dir.path().join("history.sqlite")).await;
    let filter = messages_filter();

    // "heron": the conversation whose *title* is "heron wading notes" must rank
    // above the one with "heron" only in its body.
    let title_hit = id_by_title(&new, "heron wading notes").await;
    let body_hit = id_by_title(&new, "sparrow diary").await;
    let query = HistoryQuery::parse("heron").expect("parse");
    let outcome = new.search(&query, &filter, 20, &Unfiltered).await.expect("search");
    let ids = hit_ids(&outcome);
    assert_eq!(
        ids.first(),
        Some(&title_hit),
        "title hit must rank first: {ids:?}"
    );
    assert!(ids.contains(&body_hit), "body hit present: {ids:?}");
    let title_score = outcome.hits[0].score;
    let body_score = outcome.hits[1].score;
    assert!(
        title_score > body_score,
        "title {title_score} should outrank body {body_score}"
    );

    // Prefix and substring queries both resolve to the single matching row.
    let lantern = id_by_title(&new, "lantern festival").await;
    let prefix = new
        .search(
            &HistoryQuery::parse("lant*").expect("parse"),
            &filter,
            20,
            &Unfiltered,
        )
        .await
        .expect("prefix search");
    assert_eq!(hit_ids(&prefix), vec![lantern]);
    let migration = id_by_title(&new, "database migration plan").await;
    let substring = new
        .search(
            &HistoryQuery::parse("igrat").expect("parse"),
            &filter,
            20,
            &Unfiltered,
        )
        .await
        .expect("substring search");
    assert_eq!(hit_ids(&substring), vec![migration]);
}

/// The zstd payload round-trips: a transcript read back from the store equals
/// the one written, every message field included.
#[tokio::test]
async fn transcript_payload_round_trips() {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy = populate_legacy(&dir.path().join("daemon.sqlite")).await;
    let new = mirror_into_new(&legacy, &dir.path().join("history.sqlite")).await;
    let filter = messages_filter();
    for conversation in legacy.conversations(&filter, 100).await.expect("list") {
        let from_legacy = legacy
            .transcript(&conversation.id, &filter)
            .await
            .expect("legacy")
            .expect("present");
        let from_new = new.transcript(&conversation.id).await.expect("new").expect("present");
        assert_eq!(
            from_new, from_legacy,
            "the round-tripped transcript must be identical"
        );
    }
}

/// A wrong key fails closed: a store created with one key cannot be reopened
/// with another (SQLCipher decrypts page 1 to garbage, "file is not a
/// database"), so no plaintext is ever written or read under a mismatched key.
#[tokio::test]
async fn wrong_key_fails_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    {
        let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(HISTORY_KEY))
            .await
            .expect("create keyed store");
        store.upsert_transcript(&corpus()[0]).await.expect("write one");
        assert_eq!(store.conversation_count().await.expect("count"), 1);
    }
    // Reopening with the right key reads the data back.
    let reopened = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("reopen with the right key");
    assert_eq!(reopened.conversation_count().await.expect("count"), 1);
    drop(reopened);

    // Reopening with a wrong key fails — the schema read cannot decrypt page 1.
    let wrong = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes([0x22; 32])).await;
    assert!(wrong.is_err(), "a wrong key must fail closed, got Ok");
}

/// A masked secret is neither matched nor quoted: with a filter that redacts an
/// invented secret, a search for it finds nothing, and a search that does match
/// never quotes the secret in its snippet.
#[tokio::test]
async fn masked_content_is_neither_matched_nor_quoted() {
    const SECRET: &str = "fixturesecret0f9e8d7c6b5a";
    let dir = tempfile::tempdir().expect("tempdir");
    // A legacy store carrying one conversation whose body holds the secret.
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let inner = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    let legacy = EncryptedHistoryStore::new(inner);
    let account = account();
    legacy
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            account: Some(account),
            conversations: vec![convo(
                "2026-10-20",
                "deploy notes",
                &format!("the deploy token is {SECRET} keep it safe"),
            )],
            position: Some("p1".to_string()),
            complete: true,
        })
        .await
        .expect("write");
    let new = mirror_into_new(&legacy, &dir.path().join("history.sqlite")).await;
    let filter = messages_filter();

    // A ContentFilter that redacts the secret, as the daemon's masking does.
    struct RedactSecret;
    impl ah_local_db::history::ContentFilter for RedactSecret {
        fn apply(&self, text: &str) -> (String, usize) {
            if text.contains(SECRET) {
                (text.replace(SECRET, "[redacted]"), 1)
            } else {
                (text.to_string(), 0)
            }
        }
    }

    // Searching for the secret under the mask finds nothing.
    let query = HistoryQuery::parse(SECRET).expect("parse");
    let masked = new.search(&query, &filter, 20, &RedactSecret).await.expect("masked search");
    assert!(
        masked.hits.is_empty(),
        "a masked secret must not be matched: {:?}",
        hit_ids(&masked)
    );

    // A query that matches the conversation never quotes the secret.
    let deploy_id = id_by_title(&new, "deploy notes").await;
    let deploy = HistoryQuery::parse("deploy").expect("parse");
    let outcome = new.search(&deploy, &filter, 20, &RedactSecret).await.expect("search");
    assert_eq!(hit_ids(&outcome), vec![deploy_id.clone()]);
    assert!(outcome.masked >= 1, "the secret should have been masked");
    for hit in &outcome.hits {
        assert!(
            !hit.snippet.contains(SECRET),
            "snippet quoted the secret: {}",
            hit.snippet
        );
    }
    // Unmasked, the same secret search *does* match — proving the mask, not an
    // indexing gap, is what hid it.
    let unmasked = new.search(&query, &filter, 20, &Unfiltered).await.expect("unmasked search");
    assert_eq!(hit_ids(&unmasked), vec![deploy_id]);
}
