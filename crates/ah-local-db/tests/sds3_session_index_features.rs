// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The coding-session index on FTS5 segments and its configurable features
//! (`specs/Encrypted-Chat-History-Database.md`, "The coding-session index
//! moves onto FTS5" and its sub-bullets "PostgreSQL", "Index features are
//! configurable", "Identifier parts"; operator decisions of 2026-11-25).
//!
//! Proved here:
//!
//! - the SQLite store (`Fts5HistoryStore`, `history.sqlite` under
//!   SQLCipher) and the PostgreSQL one (`PgSessionIndex` on the content
//!   store) answer every read the same for each feature set: entries,
//!   searches (hits, scores, candidate counts, features, unserved parts,
//!   suggestions) and excerpts, after rebuilds, appends and a delete;
//! - identifier-part queries: `SessionArchive`, `session_archive` and
//!   `sessionArchive` are found by `session` and by `archive`, and by each
//!   other, only with `identifier-parts`;
//! - the honest answer: without `full-trigrams` a substring query names
//!   what the store cannot serve, and with `vocabulary-trigrams` a typo gets
//!   did-you-mean suggestions from its own tenant's words only;
//! - a live append adds segments for its new turns and re-indexes only the
//!   header segment, leaving every earlier event segment as it was;
//! - a store from before the segment index (records with token rows, the
//!   conversations' external-content FTS5 tables) is migrated when it
//!   opens: segments built, the replaced tables dropped;
//! - changing the features rebuilds the affected tables;
//! - an entry past PostgreSQL's 1 MiB `tsvector` limit is written and every
//!   word of it found, as bounded segment rows (both stores answer alike).
//!
//! # Mocks
//!
//! One, justified: the PostgreSQL database carries a tenant-transaction
//! context that signs nothing (`UnsignedTenantContext`). The index opens its
//! own tenant transactions for an append (`Database::begin_tenant_tx`),
//! which refuses without a provider; the ephemeral database has no hosted
//! row-level security to satisfy, and the signed, hosted path is proved by
//! `ah-rest-server`'s `chat_history_tenant_scope_pg`. Everything else is
//! real: SQLite files (SQLCipher-keyed `history.sqlite`) in temporary
//! directories, FTS5, and PostgreSQL (`DATABASE_URL`, provided by
//! `scripts/with-ephemeral-postgres.sh`; the PostgreSQL test fails rather
//! than passes vacuously without it). Every session, text and tenant is an
//! invented fixture.

use std::collections::BTreeSet;

use ah_local_db::connection::{PoolConfig, PostgresConfig, SslMode};
use ah_local_db::history::{
    Fts5HistoryStore, HistoryIndexFeature, HistoryIndexFeatures, PgSessionIndex, SessionIndexStore,
};
use ah_local_db::{
    Database, IndexedTurnKind, MatchTier, SessionIndexAppend, SessionIndexDocument,
    SessionIndexEntry, SessionIndexMetadata, SessionIndexQuery, SessionIndexSearch,
};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const KEY: [u8; 32] = [0x5A; 32];

fn vocabulary() -> HistoryIndexFeatures {
    HistoryIndexFeatures {
        vocabulary_trigrams: true,
        ..HistoryIndexFeatures::WORDS_ONLY
    }
}

fn parts() -> HistoryIndexFeatures {
    HistoryIndexFeatures {
        identifier_parts: true,
        ..HistoryIndexFeatures::WORDS_ONLY
    }
}

fn feature_sets() -> [HistoryIndexFeatures; 5] {
    [
        HistoryIndexFeatures::WORDS_ONLY,
        HistoryIndexFeatures::default(),
        vocabulary(),
        parts(),
        HistoryIndexFeatures::ALL,
    ]
}

fn doc(
    org: &str,
    session: &str,
    texts: &[(IndexedTurnKind, &str)],
    seq: i64,
) -> SessionIndexDocument {
    SessionIndexDocument {
        org_id: org.to_string(),
        session_id: session.to_string(),
        metadata: SessionIndexMetadata {
            title: format!("Fixture {session}"),
            agent: "codex".to_string(),
            created_at: "2026-10-01T10:00:00Z".to_string(),
            updated_at: format!("2026-10-0{}T11:00:00Z", (seq % 9) + 1),
            ..SessionIndexMetadata::default()
        },
        entries: texts
            .iter()
            .enumerate()
            .map(|(i, (kind, text))| SessionIndexEntry {
                event_idx: Some(u32::try_from(i + 1).expect("small")),
                kind: *kind,
                text: (*text).to_string(),
                created_at: None,
            })
            .collect(),
        urls: Vec::new(),
        source_seq: seq,
    }
}

fn corpus(org: &str, other: &str) -> Vec<SessionIndexDocument> {
    use IndexedTurnKind::*;
    vec![
        doc(
            org,
            "s-camel",
            &[
                (
                    UserMessage,
                    "Refactor the SessionArchive store and the parseHTTPRequest helper",
                ),
                (ToolCall, "cargo test history segments"),
                (Log, "wrote /srv/data/heron_log.txt after the run"),
            ],
            4,
        ),
        doc(
            org,
            "s-snake",
            &[
                (UserMessage, "the session_archive table migrates tonight"),
                (
                    AssistantMessage,
                    "running migrations for session-archive now",
                ),
            ],
            3,
        ),
        doc(
            org,
            "s-plain",
            &[
                (UserMessage, "Planning the heron festival with lanterns"),
                (AssistantMessage, "the lanterns are bright over the river"),
            ],
            2,
        ),
        doc(
            other,
            "s-other",
            &[(
                UserMessage,
                "walrusology notes about the sessionArchive of another tenant",
            )],
            5,
        ),
    ]
}

const QUERIES: [&str; 17] = [
    "session",
    "archive",
    "SessionArchive",
    "session_archive",
    "sessionArchive",
    "igrat",
    "heron_log",
    "srv/data",
    "lantern",
    "migrations",
    "festivl",
    "walrusolgy",
    "http",
    "heron festival",
    "ab",
    "zzz",
    "the",
];

/// A `history.sqlite` with `features`, and a `daemon.sqlite` whose
/// connection the seam's reads take (the SQLite index uses it for the
/// backlog only).
struct Sqlite {
    _dir: tempfile::TempDir,
    store: Fts5HistoryStore,
    daemon: Database,
}

async fn sqlite(features: HistoryIndexFeatures) -> Sqlite {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let store = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        SymmetricKey::from_bytes(KEY),
    )
    .await
    .expect("history.sqlite");
    store.apply_index_features(features).await.expect("features");
    Sqlite {
        _dir: dir,
        store,
        daemon,
    }
}

async fn search(
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    org: &str,
    query: &str,
) -> SessionIndexSearch {
    index
        .search_session_index(
            conn,
            org,
            &SessionIndexQuery {
                query: query.to_string(),
                agent: None,
                limit: 20,
            },
        )
        .await
        .expect("search")
}

fn ids(found: &SessionIndexSearch) -> BTreeSet<String> {
    found.hits.iter().map(|hit| hit.session_id.clone()).collect()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// `found` with its hits in id order and their scores zeroed: the backends
/// agree on the hits and each hit's details, not on their order or scores
/// (SDS-AREQ16, operator decision 2026-12-05: SQLite ranks with FTS5's
/// `bm25()`, PostgreSQL with `ts_rank_cd`; see
/// `issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org`).
fn hit_set(mut found: SessionIndexSearch) -> SessionIndexSearch {
    for hit in &mut found.hits {
        hit.score = 0.0;
    }
    found.hits.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    found
}

async fn write_corpus(
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    docs: &[SessionIndexDocument],
) {
    for doc in docs {
        index.replace_session_index(conn, doc).await.expect("rebuild");
    }
}

#[tokio::test]
async fn each_feature_set_finds_what_it_indexes_on_sqlite() {
    const ORG: &str = "00000000-0000-0000-0000-000000000000";
    const OTHER: &str = "0f0f0f0f-0000-4000-8000-00000000000b";
    for features in feature_sets() {
        let db = sqlite(features).await;
        let mut conn = db.daemon.pool().acquire().await.expect("conn");
        write_corpus(&db.store, &mut conn, &corpus(ORG, OTHER)).await;
        let label = features.to_canonical();
        let find = |query: &'static str| {
            let store = &db.store;
            let daemon = &db.daemon;
            async move {
                let mut conn = daemon.pool().acquire().await.expect("conn");
                search(store, &mut conn, ORG, query).await
            }
        };
        // Words: stemmed, so `lantern` finds `lanterns` and `migrations`
        // finds `migrations`; phrases; a short word; a stop word only.
        assert_eq!(ids(&find("lantern").await), set(&["s-plain"]), "{label}");
        assert_eq!(ids(&find("migrations").await), set(&["s-snake"]), "{label}");
        assert_eq!(
            ids(&find("heron festival").await),
            set(&["s-plain"]),
            "{label}"
        );
        assert_eq!(ids(&find("zzz").await), set(&[]), "{label}");
        // `session_archive` is two words to the word tokenizer whatever the
        // features, so `archive` finds the snake and kebab spellings; the
        // camel-case one needs identifier parts or a substring index.
        let archive = ids(&find("archive").await);
        assert!(archive.contains("s-snake"), "{label}");
        assert_eq!(
            archive.contains("s-camel"),
            features.identifier_parts || features.full_trigrams || features.vocabulary_trigrams,
            "{label}: archive inside SessionArchive"
        );
        // Identifier parts: each spelling finds the others.
        let camel = ids(&find("SessionArchive").await);
        assert_eq!(
            camel.contains("s-snake"),
            features.identifier_parts,
            "{label}: SessionArchive finds session_archive"
        );
        assert!(camel.contains("s-camel"), "{label}");
        assert_eq!(
            ids(&find("http").await).contains("s-camel"),
            features.identifier_parts || features.full_trigrams || features.vocabulary_trigrams,
            "{label}: http inside parseHTTPRequest"
        );
        // Substrings inside words and paths.
        let igrat = find("igrat").await;
        assert_eq!(
            ids(&igrat).contains("s-snake"),
            features.full_trigrams || features.vocabulary_trigrams,
            "{label}: igrat"
        );
        assert!(
            ids(&find("srv/data").await).contains("s-camel"),
            "{label}: srv/data is two words"
        );
        // The honest answer.
        assert_eq!(
            igrat.features,
            features.features(),
            "{label}: a search reports its features"
        );
        if features.full_trigrams {
            assert!(igrat.unserved.is_empty(), "{label}");
        } else if features.vocabulary_trigrams {
            assert!(
                igrat.unserved.is_empty(),
                "{label}: a single word is served"
            );
            let spanning = find("heron_log").await;
            assert_eq!(spanning.unserved.len(), 1, "{label}");
            assert_eq!(
                spanning.unserved[0].needs,
                HistoryIndexFeature::FullTrigrams
            );
        } else {
            assert_eq!(igrat.unserved.len(), 1, "{label}");
            assert_eq!(igrat.unserved[0].part, "igrat");
            assert_eq!(igrat.unserved[0].needs, HistoryIndexFeature::FullTrigrams);
        }
        // Did-you-mean, from this tenant's words only.
        let typo = find("festivl").await;
        assert!(typo.hits.is_empty(), "{label}");
        if features.vocabulary_trigrams {
            assert!(
                typo.suggestions.contains(&"festival".to_string()),
                "{label}: {:?}",
                typo.suggestions
            );
            let foreign = find("walrusolgy").await;
            assert!(
                !foreign.suggestions.iter().any(|word| word == "walrusology"),
                "{label}: a suggestion names another tenant's word"
            );
        } else {
            assert!(typo.suggestions.is_empty(), "{label}");
        }
        // Tenants stay apart.
        assert_eq!(
            ids(&search(&db.store, &mut conn, OTHER, "walrusology").await),
            set(&["s-other"]),
            "{label}"
        );
        assert!(ids(&find("walrusology").await).is_empty(), "{label}");
    }
}

/// Segment rows of `session`: rowid and first turn.
async fn segments_of(store: &Fts5HistoryStore, session: &str) -> Vec<(i64, i64, i64)> {
    sqlx::query("SELECT seg, turn_start, turn_end FROM history_segments WHERE session_id = ? ORDER BY turn_start")
        .bind(session)
        .fetch_all(store.pool())
        .await
        .expect("segments")
        .iter()
        .map(|row| (row.get("seg"), row.get("turn_start"), row.get("turn_end")))
        .collect()
}

#[tokio::test]
async fn a_live_append_adds_segments_and_rewrites_only_the_header() {
    const ORG: &str = "00000000-0000-0000-0000-000000000000";
    let db = sqlite(HistoryIndexFeatures::ALL).await;
    let mut conn = db.daemon.pool().acquire().await.expect("conn");
    write_corpus(&db.store, &mut conn, &corpus(ORG, ORG)[..1]).await;
    let before = segments_of(&db.store, "s-camel").await;
    assert_eq!(
        before.len(),
        2,
        "a header and one event segment: {before:?}"
    );
    assert_eq!((before[0].1, before[0].2), (0, 3));
    let append = SessionIndexAppend {
        org_id: ORG.to_string(),
        session_id: "s-camel".to_string(),
        metadata: SessionIndexMetadata::default(),
        entries: vec![SessionIndexEntry {
            event_idx: Some(10),
            kind: IndexedTurnKind::AssistantMessage,
            text: "appended the WalrusParser fix".to_string(),
            created_at: None,
        }],
        urls: vec!["https://example.invalid/appended".to_string()],
        source_seq: 9,
    };
    db.store
        .append_session_index_retrying(&db.daemon, &append, 3)
        .await
        .expect("append");
    let after = segments_of(&db.store, "s-camel").await;
    assert_eq!(after.len(), 3, "{after:?}");
    assert_ne!(after[0].0, before[0].0, "the header segment is re-indexed");
    assert_eq!(
        after[1], before[1],
        "the earlier event segment is untouched"
    );
    assert_eq!(
        (after[2].1, after[2].2),
        (before[1].2, before[1].2 + 1),
        "one new segment"
    );
    for query in [
        "WalrusParser",
        "parser",
        "appended",
        "Refactor",
        "example.invalid/appended",
    ] {
        assert_eq!(
            ids(&search(&db.store, &mut conn, ORG, query).await),
            set(&["s-camel"]),
            "{query}"
        );
    }
    // A delete removes the entry and every segment.
    db.store.delete_session_index(&mut conn, ORG, "s-camel").await.expect("delete");
    assert!(segments_of(&db.store, "s-camel").await.is_empty());
    assert!(ids(&search(&db.store, &mut conn, ORG, "Refactor").await).is_empty());
}

#[tokio::test]
async fn a_store_with_token_rows_is_migrated_to_segments_when_it_opens() {
    const ORG: &str = "00000000-0000-0000-0000-000000000000";
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    {
        let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
            .await
            .expect("open");
        write_corpus(&store, &mut conn, &corpus(ORG, ORG)).await;
        // What a store before the segment index holds: the records, their
        // token rows, the conversations' external-content FTS5 tables, and
        // no segment tables or record of them.
        for statement in [
            "DROP TABLE history_words",
            "DROP TABLE history_subs",
            "DROP TABLE history_segments",
            "DELETE FROM history_meta WHERE key LIKE 'segment-%'",
            "CREATE TABLE chat_session_tokens (token TEXT NOT NULL, token_kind INTEGER NOT NULL, \
             session_id TEXT NOT NULL, org_id TEXT NOT NULL, \
             PRIMARY KEY (token, token_kind, session_id)) WITHOUT ROWID",
            "INSERT INTO chat_session_tokens (token, token_kind, session_id, org_id) \
             SELECT 'heron', 1, session_id, org_id FROM chat_sessions",
            "CREATE VIRTUAL TABLE conversations_words USING fts5(title, body, \
             content = 'conversations', content_rowid = 'seq')",
            "CREATE VIRTUAL TABLE conversations_subs USING fts5(title, body, \
             content = 'conversations', content_rowid = 'seq', tokenize = 'trigram')",
        ] {
            sqlx::query(statement).execute(store.pool()).await.expect(statement);
        }
        store.pool().close().await;
    }
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    assert_eq!(store.index_features(), HistoryIndexFeatures::default());
    let left: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE name IN \
         ('chat_session_tokens', 'conversations_words', 'conversations_subs')",
    )
    .fetch_all(store.pool())
    .await
    .expect("tables")
    .iter()
    .map(|row| row.get("name"))
    .collect();
    assert!(left.is_empty(), "the replaced tables are dropped: {left:?}");
    for (query, expected) in [
        ("igrat", "s-snake"),
        ("lantern", "s-plain"),
        ("heron_log", "s-camel"),
    ] {
        assert_eq!(
            ids(&search(&store, &mut conn, ORG, query).await),
            set(&[expected]),
            "{query}"
        );
    }
    // Opening again changes nothing.
    let segments = segments_of(&store, "s-snake").await;
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("third open");
    assert_eq!(segments_of(&store, "s-snake").await, segments);
}

#[tokio::test]
async fn changing_the_features_rebuilds_the_affected_tables() {
    const ORG: &str = "00000000-0000-0000-0000-000000000000";
    let db = sqlite(HistoryIndexFeatures::WORDS_ONLY).await;
    let mut conn = db.daemon.pool().acquire().await.expect("conn");
    write_corpus(&db.store, &mut conn, &corpus(ORG, ORG)).await;
    let tables = |store: &Fts5HistoryStore| {
        let pool = store.pool().clone();
        async move {
            sqlx::query("SELECT name FROM sqlite_master WHERE name IN ('history_subs', 'history_vocab_subs')")
                .fetch_all(&pool)
                .await
                .expect("tables")
                .iter()
                .map(|row| row.get::<String, _>("name"))
                .collect::<BTreeSet<String>>()
        }
    };
    assert!(tables(&db.store).await.is_empty());
    assert!(ids(&search(&db.store, &mut conn, ORG, "igrat").await).is_empty());
    let report = db.store.apply_index_features(HistoryIndexFeatures::ALL).await.expect("rebuild");
    assert!(report.rebuilt && report.records == 4, "{report:?}");
    assert_eq!(
        tables(&db.store).await,
        set(&["history_subs", "history_vocab_subs"])
    );
    assert_eq!(
        ids(&search(&db.store, &mut conn, ORG, "igrat").await),
        set(&["s-snake"])
    );
    assert_eq!(
        ids(&search(&db.store, &mut conn, ORG, "SessionArchive").await),
        set(&["s-camel", "s-other", "s-snake"])
    );
    let unchanged = db.store.apply_index_features(HistoryIndexFeatures::ALL).await.expect("same");
    assert!(!unchanged.rebuilt);
    db.store
        .apply_index_features(HistoryIndexFeatures::default())
        .await
        .expect("back");
    assert_eq!(tables(&db.store).await, set(&["history_subs"]));
    assert_eq!(
        ids(&search(&db.store, &mut conn, ORG, "igrat").await),
        set(&["s-snake"])
    );
}

/// A tenant-transaction context that signs nothing (see the module's
/// "Mocks").
#[derive(Debug)]
struct UnsignedTenantContext;

#[async_trait::async_trait]
impl ah_local_db::connection::TenantTransactionContext for UnsignedTenantContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// The PostgreSQL database of `DATABASE_URL`, migrated.
async fn postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a PostgreSQL database (run under scripts/with-ephemeral-postgres.sh)",
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("open and migrate PostgreSQL")
        .with_tenant_transaction_context(std::sync::Arc::new(UnsignedTenantContext))
}

#[tokio::test]
async fn sqlite_and_postgres_answer_every_read_the_same_for_each_feature_set() {
    let pg = postgres().await;
    for features in feature_sets() {
        let label = features.to_canonical();
        // Fresh tenants per feature set: the PostgreSQL database is shared.
        let org = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        let lite = sqlite(features).await;
        let pg_index = PgSessionIndex::with_features(features);
        let mut lc = lite.daemon.pool().acquire().await.expect("conn");
        let mut pc = pg.pool().acquire().await.expect("conn");
        let docs = corpus(&org, &other);
        write_corpus(&lite.store, &mut lc, &docs).await;
        write_corpus(&pg_index, &mut pc, &docs).await;
        let compare = |stage: &'static str| {
            let lite = &lite;
            let pg = &pg;
            let org = org.clone();
            let other = other.clone();
            let label = label.clone();
            async move {
                let mut lc = lite.daemon.pool().acquire().await.expect("conn");
                let mut pc = pg.pool().acquire().await.expect("conn");
                for tenant in [&org, &other] {
                    for query in QUERIES {
                        let l = search(&lite.store, &mut lc, tenant, query).await;
                        let p = search(&pg_index, &mut pc, tenant, query).await;
                        assert_eq!(hit_set(l), hit_set(p), "{label} {stage}: search {query:?}");
                    }
                    for id in ["s-camel", "s-snake", "s-plain", "s-other"] {
                        assert_eq!(
                            lite.store
                                .session_index_entry(&mut lc, tenant, id)
                                .await
                                .expect("entry"),
                            pg_index.session_index_entry(&mut pc, tenant, id).await.expect("entry"),
                            "{label} {stage}: entry {id}"
                        );
                        for query in ["archive", "SessionArchive", "lantern"] {
                            assert_eq!(
                                lite.store
                                    .session_index_excerpt(&mut lc, tenant, id, query, 1, 3)
                                    .await
                                    .expect("excerpt"),
                                pg_index
                                    .session_index_excerpt(&mut pc, tenant, id, query, 1, 3)
                                    .await
                                    .expect("excerpt"),
                                "{label} {stage}: excerpt {id} {query:?}"
                            );
                        }
                    }
                }
            }
        };
        compare("rebuilt").await;
        let append = SessionIndexAppend {
            org_id: org.clone(),
            session_id: "s-plain".to_string(),
            metadata: SessionIndexMetadata::default(),
            entries: vec![SessionIndexEntry {
                event_idx: Some(10),
                kind: IndexedTurnKind::AssistantMessage,
                text: "the festival moved to the riverbank".to_string(),
                created_at: None,
            }],
            urls: Vec::new(),
            source_seq: 7,
        };
        let a = lite
            .store
            .append_session_index_retrying(&lite.daemon, &append, 3)
            .await
            .expect("append");
        let b = pg_index.append_session_index_retrying(&pg, &append, 3).await.expect("append");
        assert_eq!(a, b, "{label}");
        compare("appended").await;
        lite.store.delete_session_index(&mut lc, &org, "s-snake").await.expect("delete");
        pg_index.delete_session_index(&mut pc, &org, "s-snake").await.expect("delete");
        compare("deleted").await;
    }
}

/// SDS-AREQ16 (`specs/Encrypted-Chat-History-Database.md` § "One ranking
/// for chat-history and coding-session search"), on both backends: the same
/// word, once each, in a pull-request call (created text), a user message
/// (authored) and tool output (observed) ranks created, authored, observed,
/// although the observed session is the most recent and the created one the
/// oldest: the class weights (4, 2, 1) decide before recency. Two equal
/// entries order by recency, then id. Each hit still reports its tier.
#[tokio::test]
async fn session_search_ranks_by_class_weighted_score_then_recency_on_both_backends() {
    use IndexedTurnKind::*;
    let pg = postgres().await;
    let org = uuid::Uuid::new_v4().to_string();
    let features = HistoryIndexFeatures::default();
    let lite = sqlite(features).await;
    let pg_index = PgSessionIndex::with_features(features);
    let mut lc = lite.daemon.pool().acquire().await.expect("conn");
    let mut pc = pg.pool().acquire().await.expect("conn");
    let docs = vec![
        doc(
            &org,
            "s-created",
            &[(PullRequestCall, "gh pr create --title pelicanfix")],
            1,
        ),
        doc(
            &org,
            "s-authored",
            &[(UserMessage, "please write the pelicanfix")],
            2,
        ),
        doc(
            &org,
            "s-observed",
            &[(ToolResult, "open pull requests: pelicanfix")],
            3,
        ),
        doc(&org, "s-tie-b", &[(UserMessage, "the albatross landed")], 4),
        doc(&org, "s-tie-a", &[(UserMessage, "the albatross landed")], 4),
        doc(
            &org,
            "s-tie-new",
            &[(UserMessage, "the albatross landed")],
            5,
        ),
    ];
    write_corpus(&lite.store, &mut lc, &docs).await;
    write_corpus(&pg_index, &mut pc, &docs).await;
    for (backend, found) in [
        (
            "sqlite",
            search(&lite.store, &mut lc, &org, "pelicanfix").await,
        ),
        (
            "postgres",
            search(&pg_index, &mut pc, &org, "pelicanfix").await,
        ),
    ] {
        let order: Vec<&str> = found.hits.iter().map(|hit| hit.session_id.as_str()).collect();
        assert_eq!(
            order,
            ["s-created", "s-authored", "s-observed"],
            "{backend}: {found:?}"
        );
        let tiers: Vec<MatchTier> = found.hits.iter().map(|hit| hit.tier).collect();
        assert_eq!(
            tiers,
            [MatchTier::Created, MatchTier::Authored, MatchTier::Observed],
            "{backend}"
        );
        assert!(
            found.hits.windows(2).all(|pair| pair[0].score > pair[1].score),
            "{backend}: the scores decide: {found:?}"
        );
    }
    for (backend, found) in [
        (
            "sqlite",
            search(&lite.store, &mut lc, &org, "albatross").await,
        ),
        (
            "postgres",
            search(&pg_index, &mut pc, &org, "albatross").await,
        ),
    ] {
        let order: Vec<&str> = found.hits.iter().map(|hit| hit.session_id.as_str()).collect();
        assert_eq!(
            order,
            ["s-tie-new", "s-tie-a", "s-tie-b"],
            "{backend}: {found:?}"
        );
    }
}

/// An entry whose text yields a word vector past PostgreSQL's 1 MiB limit
/// (<https://www.postgresql.org/docs/current/textsearch-limitations.html>)
/// is written and every word of it found, on PostgreSQL as on SQLite
/// (`specs/Encrypted-Chat-History-Database.md`, "PostgreSQL indexes segments
/// too"): FSA13's re-run could not write such a session on PostgreSQL. The
/// text is about 3 MB of 200,000 distinct invented words in assistant
/// messages, a full URL list (4,096 URLs), and a word in a user message.
#[tokio::test]
async fn an_entry_past_the_tsvector_limit_is_indexed_and_found_whole() {
    let pg = postgres().await;
    let org = uuid::Uuid::new_v4().to_string();
    let words: Vec<String> = (0..200_000).map(|n| format!("zq{n:06}walrus")).collect();
    let mut texts: Vec<(IndexedTurnKind, String)> = words
        // 2,000 words of 15 bytes stay under a message's 32 KiB bound.
        .chunks(2_000)
        .map(|chunk| (IndexedTurnKind::AssistantMessage, chunk.join(" ")))
        .collect();
    texts.push((
        IndexedTurnKind::UserMessage,
        "the heronlantern question".to_string(),
    ));
    let borrowed: Vec<(IndexedTurnKind, &str)> =
        texts.iter().map(|(kind, text)| (*kind, text.as_str())).collect();
    let mut big = doc(&org, "s-big", &borrowed, 3);
    // A full URL list (at most 4,096 URLs).
    big.urls = (0..4_096).map(|n| format!("https://example.invalid/p{n:05}/zz")).collect();
    let small = doc(
        &org,
        "s-small",
        &[(IndexedTurnKind::UserMessage, "the heronlantern elsewhere")],
        2,
    );
    for features in [
        HistoryIndexFeatures::default(),
        HistoryIndexFeatures::WORDS_ONLY,
    ] {
        let label = features.to_canonical();
        let lite = sqlite(features).await;
        let pg_index = PgSessionIndex::with_features(features);
        let mut lc = lite.daemon.pool().acquire().await.expect("conn");
        let mut pc = pg.pool().acquire().await.expect("conn");
        for doc in [&big, &small] {
            lite.store.replace_session_index(&mut lc, doc).await.expect("sqlite rebuild");
            pg_index
                .replace_session_index(&mut pc, doc)
                .await
                .unwrap_or_else(|error| panic!("{label}: PostgreSQL rebuild: {error}"));
        }
        // The first, a middle and the last word of the tool output, a URL,
        // and the message.
        for query in [
            words[0].as_str(),
            words[100_000].as_str(),
            words[199_999].as_str(),
            "p04095",
        ] {
            let l = search(&lite.store, &mut lc, &org, query).await;
            let p = search(&pg_index, &mut pc, &org, query).await;
            assert_eq!(ids(&p), set(&["s-big"]), "{label}: {query} on PostgreSQL");
            assert_eq!(hit_set(l), hit_set(p), "{label}: {query}");
        }
        let both = search(&pg_index, &mut pc, &org, "heronlantern").await;
        assert_eq!(ids(&both), set(&["s-big", "s-small"]), "{label}");
        assert_eq!(
            hit_set(both),
            hit_set(search(&lite.store, &mut lc, &org, "heronlantern").await),
            "{label}"
        );
        let rows: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM history_index_segments \
             WHERE org_id = $1 AND conversation_id = 's-big'",
        )
        .bind(&org)
        .fetch_one(&mut *pc)
        .await
        .expect("rows")
        .get("n");
        assert!(
            rows > 30,
            "{label}: the entry is in many bounded rows ({rows})"
        );
        pg_index.delete_session_index(&mut pc, &org, "s-big").await.expect("delete");
        let left: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM history_index_segments \
             WHERE org_id = $1 AND conversation_id = 's-big'",
        )
        .bind(&org)
        .fetch_one(&mut *pc)
        .await
        .expect("rows")
        .get("n");
        assert_eq!(left, 0, "{label}: the rows go with their entry");
    }
}

/// The modules the spec weighs that the bundled SQLCipher has: FTS5 and
/// `fts5vocab` (needed) and `dbstat` (the measurement's table sizes);
/// `spellfix1`, the spec's alternative for the vocabulary trigrams, is not
/// built in.
#[tokio::test]
async fn the_bundled_sqlcipher_modules() {
    let db = sqlite(HistoryIndexFeatures::default()).await;
    let modules: BTreeSet<String> = sqlx::query("SELECT name FROM pragma_module_list")
        .fetch_all(db.store.pool())
        .await
        .expect("module list")
        .iter()
        .map(|row| row.get::<String, _>("name"))
        .collect();
    assert!(modules.contains("fts5") && modules.contains("fts5vocab"));
    // The measurement reads table sizes from `dbstat`.
    assert!(modules.contains("dbstat"));
    // `spellfix1` is not built in (2026-11-25), so the vocabulary trigrams
    // are an FTS5 table; this only records it.
    let _spellfix1 = modules.contains("spellfix1");
}
