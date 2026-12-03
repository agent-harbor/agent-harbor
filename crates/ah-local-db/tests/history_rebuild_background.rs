// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 0.6.18 HF-rebuild-bg: a store's open never rebuilds its segment tables
//! inline. When the recorded segment index is of another format (or its
//! features are unreadable) and nothing asks for features, the open records
//! the rebuild and returns; the server drops the old tables ONE PER
//! TRANSACTION in the background, creates the new ones and reindexes.
//!
//! On production (2026-12-02) every history open fell into this branch and
//! dropped every FTS table (~48 GB of pages walked and freed) in one
//! transaction, which never committed before the hub restarted.
//!
//! A store that records NO segment index but holds data (production's,
//! whose first rebuild never reached the end, where the meta is written) is
//! left to the background too, and its open reads no legacy token table
//! (0.6.18 HF-rebuild-nometa).
//!
//! Revert checks: the open rebuilds inline (it drops tables), the drops
//! run in one transaction (one step drops them all), and a store without
//! the meta rebuilt inline.
//!
//! CRITICAL SAFETY: invented fixtures in a temporary directory; a fixed test
//! key.

use ah_local_db::history::{Fts5HistoryStore, SessionIndexStore};
use ah_local_db::{
    Database, IndexedTurnKind, PoolConfig, SessionIndexDocument, SessionIndexEntry,
    SessionIndexMetadata, SessionIndexQuery,
};
use ah_vault_crypto::SymmetricKey;

const KEY: [u8; 32] = [0x6E; 32];
const ORG: &str = "00000000-0000-0000-0000-000000000000";
const RECORDS: usize = 8;

/// The drop and decode counters are process-wide: the tests that read them
/// take turns.
static COUNTERS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn session(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn document(session_id: &str, text: String) -> SessionIndexDocument {
    SessionIndexDocument {
        org_id: ORG.to_string(),
        session_id: session_id.to_string(),
        metadata: SessionIndexMetadata {
            title: format!("Fixture {session_id}"),
            agent: "codex".to_string(),
            created_at: "2026-11-01T10:00:00Z".to_string(),
            updated_at: "2026-11-02T11:00:00Z".to_string(),
            ..SessionIndexMetadata::default()
        },
        entries: vec![SessionIndexEntry {
            event_idx: Some(1),
            kind: IndexedTurnKind::UserMessage,
            text,
            created_at: None,
        }],
        urls: Vec::new(),
        source_seq: 1,
    }
}

/// The old tables a rebuild drops that exist now.
async fn old_tables(store: &Fts5HistoryStore) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN \
         ('history_words_v2', 'history_words', 'history_subs', 'history_vocab_subs', \
          'history_vocab', 'history_segments', 'conversations_words', 'conversations_subs', \
          'chat_session_tokens') ORDER BY name",
    )
    .fetch_all(store.pool())
    .await
    .expect("tables")
}

async fn meta(store: &Fts5HistoryStore, key: &str) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM history_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(store.pool())
        .await
        .expect("meta")
}

/// @tag hub-perf
#[tokio::test]
async fn a_store_whose_index_must_be_rebuilt_opens_at_once_and_drops_a_table_per_transaction() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open");
    for n in 0..RECORDS {
        let doc = document(&session(n), format!("the kingfisher dived for minnows {n}"));
        store.replace_session_index(&mut conn, &doc).await.expect("a record");
    }
    // A segment index of a format this build does not serve: the open's
    // catch-all (production's case).
    let recorded = meta(&store, "segment-index").await.expect("segment-index meta");
    assert!(recorded.contains("format=3"), "{recorded}");
    sqlx::query("UPDATE history_meta SET value = ? WHERE key = 'segment-index'")
        .bind(recorded.replace("format=3", "format=1"))
        .execute(store.pool())
        .await
        .expect("an older format");
    let tables_before = old_tables(&store).await;
    // The default features' tables: history_words, history_subs and
    // history_segments (the vocabulary tables come with other features).
    assert!(tables_before.len() >= 3, "{tables_before:?}");
    drop(store);

    // The open records the rebuild and drops nothing.
    let drops = ah_local_db::history::rebuild_drops_for_tests();
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    assert_eq!(
        ah_local_db::history::rebuild_drops_for_tests() - drops,
        0,
        "the open dropped no table: the rebuild is left to the background"
    );
    assert_eq!(old_tables(&store).await, tables_before);
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_some());
    assert!(store.reindex_pending().await.expect("pending"));

    // One step drops ONE table, committed: a restart keeps it.
    let first = store.reindex_step().await.expect("a step");
    assert!(first.is_some());
    let after_one = old_tables(&store).await;
    assert_eq!(
        after_one.len() + 1,
        tables_before.len(),
        "one step dropped exactly one table: {tables_before:?} -> {after_one:?}"
    );
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("restart");
    assert_eq!(
        old_tables(&store).await,
        after_one,
        "the drop survived the restart"
    );

    // The rest of the rebuild: the drops, the new tables, the records.
    let decodes = ah_local_db::history::reindex_decodes_for_tests();
    store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rebuild");
    assert_eq!(
        ah_local_db::history::reindex_decodes_for_tests() - decodes,
        RECORDS as u64,
        "every record was indexed again"
    );
    assert!(!store.reindex_pending().await.expect("pending"));
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_none());
    assert!(
        meta(&store, "segment-index").await.expect("meta").contains("format=3"),
        "the tables record the current format"
    );
    let hits = store
        .search_session_index(
            &mut conn,
            ORG,
            &SessionIndexQuery {
                query: "kingfisher".to_string(),
                agent: None,
                limit: 100,
            },
        )
        .await
        .expect("search")
        .hits;
    assert_eq!(
        hits.len(),
        RECORDS,
        "every record is found after the rebuild"
    );
}

/// @tag hub-perf
#[tokio::test]
async fn a_store_that_records_no_segment_index_but_holds_data_opens_at_once() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open");
    for n in 0..RECORDS {
        let doc = document(&session(n), format!("the heron waded for frogs {n}"));
        store.replace_session_index(&mut conn, &doc).await.expect("a record");
    }
    // Production's store: no segment-index meta (its first rebuild never
    // ended) and the legacy token rows still there.
    for statement in [
        "DELETE FROM history_meta WHERE key LIKE 'segment-%'",
        "CREATE TABLE chat_session_tokens (token TEXT NOT NULL, token_kind INTEGER NOT NULL, \
         session_id TEXT NOT NULL, org_id TEXT NOT NULL, \
         PRIMARY KEY (token, token_kind, session_id)) WITHOUT ROWID",
        "INSERT INTO chat_session_tokens (token, token_kind, session_id, org_id) \
         SELECT 'heron', 1, session_id, org_id FROM chat_sessions",
    ] {
        sqlx::query(statement).execute(store.pool()).await.expect(statement);
    }
    let tables_before = old_tables(&store).await;
    assert!(
        tables_before.iter().any(|table| table == "chat_session_tokens"),
        "{tables_before:?}"
    );
    drop(store);

    let drops = ah_local_db::history::rebuild_drops_for_tests();
    let decodes = ah_local_db::history::reindex_decodes_for_tests();
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    assert_eq!(
        ah_local_db::history::rebuild_drops_for_tests() - drops,
        0,
        "a store without the meta opened at once: the open dropped no table"
    );
    assert_eq!(
        ah_local_db::history::reindex_decodes_for_tests() - decodes,
        0,
        "the open indexed no record"
    );
    assert_eq!(old_tables(&store).await, tables_before);
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_some());

    store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rebuild");
    assert!(!store.reindex_pending().await.expect("pending"));
    assert!(
        !old_tables(&store).await.iter().any(|table| table == "chat_session_tokens"),
        "the legacy token table is dropped"
    );
    assert!(meta(&store, "segment-index").await.expect("meta").contains("format=3"));
    let hits = store
        .search_session_index(
            &mut conn,
            ORG,
            &SessionIndexQuery {
                query: "heron".to_string(),
                agent: None,
                limit: 100,
            },
        )
        .await
        .expect("search")
        .hits;
    assert_eq!(hits.len(), RECORDS, "every record is found after the rebuild");
}

/// The WAL's frames, from its size: a 32-byte header, then frames of a
/// 24-byte header and a page.
fn wal_frames(db: &std::path::Path, page: i64) -> u64 {
    let wal = std::path::PathBuf::from(format!("{}-wal", db.display()));
    let len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    len.saturating_sub(32) / (24 + u64::try_from(page).expect("page size"))
}

async fn secure_delete(conn: &mut sqlx::AnyConnection) -> i64 {
    sqlx::query_scalar("PRAGMA secure_delete")
        .fetch_one(conn)
        .await
        .expect("secure_delete")
}

/// @tag hub-perf
#[tokio::test]
async fn a_drop_step_writes_no_freed_page_to_the_wal_and_restores_secure_delete() {
    const ROWS: i64 = 2400;
    const ROW_BYTES: i64 = 2000;
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open");
    for n in 0..RECORDS {
        let doc = document(&session(n), format!("the plover ran along the shore {n}"));
        store.replace_session_index(&mut conn, &doc).await.expect("a record");
    }
    // A large old table, the first a rebuild drops, and a segment index of
    // another format.
    sqlx::query("CREATE TABLE history_words_v2 (body BLOB NOT NULL)")
        .execute(store.pool())
        .await
        .expect("old table");
    sqlx::query(&format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {ROWS}) \
         INSERT INTO history_words_v2 (body) SELECT randomblob({ROW_BYTES}) FROM n"
    ))
    .execute(store.pool())
    .await
    .expect("old rows");
    let recorded = meta(&store, "segment-index").await.expect("segment-index meta");
    sqlx::query("UPDATE history_meta SET value = ? WHERE key = 'segment-index'")
        .bind(recorded.replace("format=3", "format=1"))
        .execute(store.pool())
        .await
        .expect("an older format");
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_some());
    let tables_before = old_tables(&store).await;
    let page: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(store.pool())
        .await
        .expect("page size");
    let table_pages = u64::try_from(ROWS * ROW_BYTES / page).expect("pages");

    // The pool's other connections (it holds 4): the step runs on the
    // fourth. SQLCipher keys every connection with `secure_delete` on.
    let mut others = Vec::new();
    for _ in 0..3 {
        others.push(store.pool().acquire().await.expect("a pooled connection"));
    }
    for other in &mut others {
        assert_eq!(secure_delete(other).await, 1, "SQLCipher turns secure_delete on");
    }
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(store.pool())
        .await
        .expect("checkpoint");
    assert_eq!(wal_frames(&path, page), 0, "the WAL starts empty");

    // A step that fails inside its DROP: rolled back, and its connection
    // back to secure_delete on.
    let drops = ah_local_db::history::rebuild_drops_for_tests();
    ah_local_db::history::fail_next_rebuild_drop_for_tests();
    assert!(store.reindex_step().await.is_err(), "the injected failure");
    assert_eq!(ah_local_db::history::rebuild_drops_for_tests(), drops);
    {
        let mut dropping = store.pool().acquire().await.expect("the dropping connection");
        assert_eq!(
            secure_delete(&mut dropping).await,
            1,
            "the dropping connection has secure_delete back on after a failed step"
        );
    }
    assert_eq!(old_tables(&store).await, tables_before, "the failed step dropped nothing");

    // One step: the old table is dropped, writing no freed page.
    store.reindex_step().await.expect("a step").expect("a drop ran");
    assert!(
        !old_tables(&store).await.iter().any(|table| table == "history_words_v2"),
        "the step dropped the old table"
    );
    let frames = wal_frames(&path, page);
    assert!(
        frames * 10 < table_pages,
        "the drop wrote no freed page to the WAL: {frames} frames for a table of {table_pages} pages"
    );
    {
        let mut dropping = store.pool().acquire().await.expect("the dropping connection");
        assert_eq!(
            secure_delete(&mut dropping).await,
            1,
            "the dropping connection has secure_delete back on after a drop"
        );
    }
    for other in &mut others {
        assert_eq!(
            secure_delete(other).await,
            1,
            "the pool's other connections are untouched"
        );
    }
}
