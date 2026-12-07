// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `history.sqlite` written in the previous segment format stays
//! searchable while it is upgraded (`specs/Encrypted-Chat-History-Database.md`,
//! "Opening the store at start", "A segment-format upgrade keeps search
//! available"; operator decision 2026-11-26).
//!
//! Proved here, for three feature sets (words only, the default, all):
//!
//! - opening a store of the previous format serves at once: it rebuilds
//!   nothing before it returns, and records the upgrade;
//! - the session index's search, the chat-history search of coding
//!   sessions, and the adapter conversations' search find the same records
//!   before the rebuild, part-way through it (some records rebuilt, some
//!   not), and after it, as the store found before it was rewritten in the
//!   previous format; excerpts read both formats' records;
//! - a live append to a record not yet rebuilt rebuilds it first, so no
//!   record is ever split across the two formats;
//! - a rebuild stopped part-way (the store closed, as a crash leaves it)
//!   resumes on the next open where it stopped;
//! - once every record is rebuilt the previous format's tables are dropped,
//!   and the ranking is the current format's again.
//!
//! # Mocks
//!
//! None. The stores are real SQLCipher files in temporary directories, and
//! the previous format is written by that format's writer, kept for this test
//! (`Fts5HistoryStore::rewrite_in_previous_segment_format_for_tests`: one
//! word row per segment, rowid the segment, no per-segment format). Every
//! session, conversation and text is an invented fixture.

use std::collections::BTreeSet;

use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE, SESSION_HISTORY_SOURCE,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    Fts5HistoryStore, HistoryFilter, HistoryIndexFeatures, SessionIndexStore, Unfiltered,
};
use ah_local_db::{
    Database, IndexedTurnKind, PoolConfig, SessionIndexAppend, SessionIndexDocument,
    SessionIndexEntry, SessionIndexMetadata, SessionIndexQuery, SessionIndexSearch,
};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const KEY: [u8; 32] = [0x6B; 32];
const ORG: &str = "00000000-0000-0000-0000-000000000000";

/// How many coding entries the store holds: enough for a rebuild of several
/// batches when it is stepped a few records at a time.
const ENTRIES: usize = 24;

/// The words of the corpus: entry `n` holds `zebra` (every entry), `quokka`
/// (every third, in a tool result), `narwhal` (every fifth, in an assistant
/// message), `heron_log.txt` (every fourth, in a log), `SessionArchive`
/// (every seventh, in its title) and `lantern festival` (entry 11 only).
fn entry(n: usize) -> SessionIndexDocument {
    use IndexedTurnKind::{AssistantMessage, Log, ToolResult, UserMessage};
    let mut texts: Vec<(IndexedTurnKind, String)> =
        vec![(UserMessage, format!("the zebra crossed road {n}"))];
    if n.is_multiple_of(3) {
        texts.push((ToolResult, "a quokka appeared in the output".to_string()));
    }
    if n.is_multiple_of(5) {
        texts.push((
            AssistantMessage,
            "a narwhal surfaced near the pier".to_string(),
        ));
    }
    if n.is_multiple_of(4) {
        texts.push((
            Log,
            "wrote /srv/data/heron_log.txt after the run".to_string(),
        ));
    }
    if n == 11 {
        texts.push((
            UserMessage,
            "planning the lantern festival tonight".to_string(),
        ));
    }
    let title = if n.is_multiple_of(7) {
        format!("Refactor the SessionArchive store {n}")
    } else {
        format!("Fixture entry {n}")
    };
    SessionIndexDocument {
        org_id: ORG.to_string(),
        session_id: session(n),
        metadata: SessionIndexMetadata {
            title,
            agent: "codex".to_string(),
            created_at: "2026-11-01T10:00:00Z".to_string(),
            updated_at: format!("2026-11-{:02}T11:00:00Z", (n % 27) + 1),
            ..SessionIndexMetadata::default()
        },
        entries: texts
            .into_iter()
            .enumerate()
            .map(|(i, (kind, text))| SessionIndexEntry {
                event_idx: Some(u32::try_from(i + 1).expect("small")),
                kind,
                text,
                created_at: None,
            })
            .collect(),
        urls: vec![format!("https://example.invalid/fixture/{n}")],
        source_seq: i64::try_from(n).expect("small") + 1,
    }
}

fn session(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

/// One invented Slack channel-day conversation.
fn conversation(day: &str, title: &str, body: &str) -> ConversationTranscript {
    ConversationTranscript {
        conversation: Conversation {
            id: format!("slack:C0UPG/{day}"),
            source: MESSAGES_SOURCE.to_string(),
            partition: None,
            platform: "slack".to_string(),
            platform_conversation_id: Some(format!("C0UPG/{day}")),
            unit: ConversationUnit::SlidingWindow,
            title: title.to_string(),
            participants: vec!["Fixture Ada".to_string()],
            first_activity: Some(format!("{day}T08:00:00.000Z")),
            last_activity: Some(format!("{day}T09:00:00.000Z")),
            message_count: 1,
            url: None,
        },
        messages: vec![HistoryMessage {
            message: InboundMessage {
                channel_type: "slack".to_string(),
                platform_message_id: "1.0".to_string(),
                platform_chat_id: "C0UPG".to_string(),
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

fn conversations() -> Vec<ConversationTranscript> {
    vec![
        conversation("2026-11-20", "zebra sightings", "a zebra by the heron pond"),
        conversation(
            "2026-11-21",
            "lantern notes",
            "bright lanterns over the river",
        ),
        conversation(
            "2026-11-22",
            "database plan",
            "migrate the sqlite database tonight",
        ),
    ]
}

/// The session-index queries: words, a phrase, an identifier, an identifier
/// part, a path substring, a mid-word substring and a word no record holds.
const QUERIES: [&str; 11] = [
    "zebra",
    "quokka",
    "narwhal",
    "zebra quokka",
    "lantern festival",
    "SessionArchive",
    "archive",
    "heron_log",
    "srv/data",
    "uokk",
    "walrus",
];

/// The chat-history queries over coding sessions and conversations.
const HISTORY_QUERIES: [&str; 5] = ["zebra", "quokka", "lantern", "database", "heron"];

/// What every search of a store finds: the session index's hits per query,
/// and the chat-history search's per query and source.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    index: Vec<(String, BTreeSet<String>)>,
    history: Vec<(String, String, BTreeSet<String>)>,
}

async fn index_search(
    store: &Fts5HistoryStore,
    conn: &mut sqlx::AnyConnection,
    query: &str,
) -> SessionIndexSearch {
    store
        .search_session_index(
            conn,
            ORG,
            &SessionIndexQuery {
                query: query.to_string(),
                agent: None,
                limit: 100,
            },
        )
        .await
        .expect("session index search")
}

async fn found(store: &Fts5HistoryStore, conn: &mut sqlx::AnyConnection) -> Found {
    let mut index = Vec::new();
    for query in QUERIES {
        let hits = index_search(store, conn, query).await;
        index.push((
            query.to_string(),
            hits.hits.iter().map(|hit| hit.session_id.clone()).collect(),
        ));
    }
    let mut history = Vec::new();
    for source in [MESSAGES_SOURCE, SESSION_HISTORY_SOURCE] {
        let filter = HistoryFilter::of_sources(&[source]);
        for raw in HISTORY_QUERIES {
            let query = HistoryQuery::parse(raw).expect("parse");
            let outcome = store.search(&query, &filter, 100, &Unfiltered).await.expect("search");
            history.push((
                source.to_string(),
                raw.to_string(),
                outcome.hits.iter().map(|hit| hit.conversation.id.clone()).collect(),
            ));
        }
    }
    Found { index, history }
}

/// The ranks of a store's session-index hits per query: their order and
/// tiers. The scores are not compared: they are FTS5 `bm25()` sums
/// (SDS-AREQ17), and the previous format's word rows (one per segment, no
/// classes) give other statistics than the current format's.
async fn ranks(
    store: &Fts5HistoryStore,
    conn: &mut sqlx::AnyConnection,
) -> Vec<Vec<(String, String)>> {
    let mut out = Vec::new();
    for query in QUERIES {
        let hits = index_search(store, conn, query).await;
        out.push(
            hits.hits
                .iter()
                .map(|hit| {
                    (
                        hit.session_id.clone(),
                        format!("{:?}/{}", hit.tier, hit.phrase),
                    )
                })
                .collect(),
        );
    }
    out
}

/// The store's segments per format.
async fn formats(store: &Fts5HistoryStore) -> (i64, i64) {
    let row = sqlx::query(
        "SELECT SUM(CASE WHEN format = 2 THEN 1 ELSE 0 END) AS previous, \
                SUM(CASE WHEN format = 3 THEN 1 ELSE 0 END) AS current \
         FROM history_segments",
    )
    .fetch_one(store.pool())
    .await
    .expect("formats");
    (
        row.try_get::<Option<i64>, _>("previous").expect("previous").unwrap_or(0),
        row.try_get::<Option<i64>, _>("current").expect("current").unwrap_or(0),
    )
}

/// The records that have segments of both formats: none, ever.
async fn split_records(store: &Fts5HistoryStore) -> Vec<String> {
    sqlx::query(
        "SELECT session_id FROM history_segments GROUP BY session_id \
         HAVING COUNT(DISTINCT format) > 1",
    )
    .fetch_all(store.pool())
    .await
    .expect("split records")
    .iter()
    .map(|row| row.get("session_id"))
    .collect()
}

async fn previous_tables(store: &Fts5HistoryStore) -> BTreeSet<String> {
    sqlx::query(
        "SELECT name FROM sqlite_master WHERE name IN \
         ('history_words_v2', 'idx_history_segments_previous') \
         UNION SELECT key FROM history_meta WHERE key = 'segment-index-upgrade'",
    )
    .fetch_all(store.pool())
    .await
    .expect("tables")
    .iter()
    .map(|row| row.get::<String, _>("name"))
    .collect()
}

/// The bytes of the segment index's tables (`dbstat`): the word tables of
/// both formats, and the rest (segments, full trigrams, vocabulary).
async fn index_bytes(store: &Fts5HistoryStore) -> (u64, u64) {
    let rows = sqlx::query("SELECT name, SUM(pgsize) AS bytes FROM dbstat GROUP BY name")
        .fetch_all(store.pool())
        .await
        .expect("dbstat");
    let (mut words, mut rest) = (0u64, 0u64);
    for row in &rows {
        let name: String = row.get("name");
        let bytes = u64::try_from(row.get::<i64, _>("bytes")).unwrap_or(0);
        if name.starts_with("history_words") {
            words += bytes;
        } else if name.starts_with("history_s")
            || name.starts_with("history_vocab")
            || name.starts_with("idx_history_segments")
            || name.starts_with("sqlite_autoindex_history_segments")
        {
            rest += bytes;
        }
    }
    (words, rest)
}

async fn open(path: &std::path::Path) -> Fts5HistoryStore {
    Fts5HistoryStore::open(path, SymmetricKey::from_bytes(KEY)).await.expect("open")
}

/// Close a store as a process that ends leaves it.
async fn close(store: Fts5HistoryStore) {
    store.pool().close().await;
}

#[tokio::test]
async fn a_store_of_the_previous_format_is_searched_alike_before_during_and_after_its_rebuild() {
    let vocabulary = HistoryIndexFeatures {
        vocabulary_trigrams: true,
        identifier_parts: true,
        ..HistoryIndexFeatures::WORDS_ONLY
    };
    for features in [
        HistoryIndexFeatures::WORDS_ONLY,
        HistoryIndexFeatures::default(),
        vocabulary,
        HistoryIndexFeatures::ALL,
    ] {
        upgrade_with(features).await;
    }
}

async fn upgrade_with(features: HistoryIndexFeatures) {
    let label = features.to_canonical();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");

    // The store as the current format writes it, and what it finds.
    let store = open(&path).await;
    store.apply_index_features(features).await.expect("features");
    for n in 0..ENTRIES {
        store.replace_session_index(&mut conn, &entry(n)).await.expect("entry");
    }
    for transcript in conversations() {
        store.upsert_transcript(&transcript).await.expect("conversation");
    }
    let expected = found(&store, &mut conn).await;
    let expected_ranks = ranks(&store, &mut conn).await;
    let expected_bytes = index_bytes(&store).await;
    for (query, hits) in &expected.index {
        // What every feature set finds (the rest depend on the features).
        if [
            "zebra",
            "quokka",
            "narwhal",
            "zebra quokka",
            "lantern festival",
            "SessionArchive",
        ]
        .contains(&query.as_str())
        {
            assert!(!hits.is_empty(), "{label}: {query} finds something");
        }
    }
    assert!(
        expected.history.iter().filter(|(_, _, hits)| !hits.is_empty()).count() >= 6,
        "{label}: the chat-history searches find records: {:?}",
        expected.history
    );

    // Rewritten in the previous format, as a store of the previous release.
    store
        .rewrite_in_previous_segment_format_for_tests()
        .await
        .expect("previous format");
    close(store).await;

    // Opening it serves at once: nothing is rebuilt before it returns.
    let store = open(&path).await;
    assert!(
        store.segment_upgrade_pending().await.expect("pending"),
        "{label}"
    );
    let (previous, current) = formats(&store).await;
    assert!(
        previous > 0 && current == 0,
        "{label}: {previous} / {current}"
    );
    assert_eq!(store.index_features(), features, "{label}");
    assert_eq!(
        found(&store, &mut conn).await,
        expected,
        "{label}: before the rebuild"
    );
    let excerpt = store
        .session_index_excerpt(&mut conn, ORG, &session(3), "quokka", 1, 3)
        .await
        .expect("excerpt")
        .expect("an entry");
    assert!(
        excerpt.total_matches > 0,
        "{label}: an excerpt of a record not rebuilt"
    );

    // Part-way: some records rebuilt, some not.
    let step = store.upgrade_segments_step(5).await.expect("step");
    assert_eq!(step.records, 5, "{label}: {step:?}");
    assert!(!step.finished);
    let (previous, current) = formats(&store).await;
    assert!(
        previous > 0 && current > 0,
        "{label}: {previous} / {current}"
    );
    assert_eq!(
        found(&store, &mut conn).await,
        expected,
        "{label}: during the rebuild"
    );

    // A live append to a record not yet rebuilt rebuilds it first.
    let appended = session(ENTRIES - 1);
    let append = SessionIndexAppend {
        org_id: ORG.to_string(),
        session_id: appended.clone(),
        metadata: SessionIndexMetadata::default(),
        entries: vec![SessionIndexEntry {
            event_idx: Some(40),
            kind: IndexedTurnKind::AssistantMessage,
            text: "a pelican landed on the pier".to_string(),
            created_at: None,
        }],
        urls: Vec::new(),
        source_seq: 99,
    };
    store.append_session_index_retrying(&daemon, &append, 3).await.expect("append");
    assert!(
        split_records(&store).await.is_empty(),
        "{label}: a record split"
    );
    let pelican = index_search(&store, &mut conn, "pelican").await;
    assert_eq!(
        pelican.hits.iter().map(|hit| hit.session_id.clone()).collect::<Vec<_>>(),
        vec![appended.clone()],
        "{label}"
    );
    assert_eq!(
        found(&store, &mut conn).await,
        expected,
        "{label}: after the append"
    );

    // Stopped part-way, as a crash leaves it; the next open resumes.
    store.upgrade_segments_step(5).await.expect("second step");
    let (before_crash, _) = formats(&store).await;
    close(store).await;
    let store = open(&path).await;
    assert!(
        store.segment_upgrade_pending().await.expect("pending"),
        "{label}"
    );
    assert_eq!(
        formats(&store).await.0,
        before_crash,
        "{label}: nothing redone or lost"
    );
    assert_eq!(
        found(&store, &mut conn).await,
        expected,
        "{label}: after the reopen"
    );

    // The rest, a batch at a time; the index is largest after the last
    // record is rebuilt and before the previous tables go.
    let (current_words, current_rest) = expected_bytes;
    let mut peak = index_bytes(&store).await;
    let mut rebuilt = 0u64;
    loop {
        let step = store.upgrade_segments_step(4).await.expect("step");
        rebuilt += step.records;
        if step.finished {
            break;
        }
        let now = index_bytes(&store).await;
        if now.0 + now.1 > peak.0 + peak.1 {
            peak = now;
        }
    }
    assert!(rebuilt > 0, "{label}");
    let after = index_bytes(&store).await;
    // Only the word table is doubled: at most the previous format's word
    // table and the current one, beside the shared tables.
    assert!(
        peak.0 + peak.1 <= 2 * (current_words + current_rest),
        "{label}: peak {peak:?} against {expected_bytes:?}"
    );
    {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "disk {label}: current index words {current_words} B + other {current_rest} B; \
             peak during the upgrade words {} B + other {} B ({:.2}x); after {} B + {} B",
            peak.0,
            peak.1,
            (peak.0 + peak.1) as f64 / (current_words + current_rest).max(1) as f64,
            after.0,
            after.1
        );
    }
    let done = store.finish_segment_upgrade().await.expect("finish");
    assert!(done.finished, "{label}: {done:?}");
    assert!(!store.segment_upgrade_pending().await.expect("pending"));
    assert_eq!(formats(&store).await.0, 0, "{label}");
    assert!(split_records(&store).await.is_empty(), "{label}");
    assert!(
        previous_tables(&store).await.is_empty(),
        "{label}: the previous format's tables are dropped: {:?}",
        previous_tables(&store).await
    );
    assert_eq!(
        found(&store, &mut conn).await,
        expected,
        "{label}: after the rebuild"
    );
    let mut after_ranks = ranks(&store, &mut conn).await;
    // The appended entry's new turn does not change any rank of the
    // queries, which none of them names; compare all of them.
    assert_eq!(
        std::mem::take(&mut after_ranks),
        expected_ranks,
        "{label}: the current format's ranking"
    );
    // Opening again changes nothing.
    close(store).await;
    let store = open(&path).await;
    assert!(!store.segment_upgrade_pending().await.expect("pending"));
    assert_eq!(
        found(&store, &mut conn).await,
        expected,
        "{label}: a later open"
    );
    drop(conn);
    close(store).await;
    daemon.pool().close().await;
}
