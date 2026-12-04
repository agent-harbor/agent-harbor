// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 0.6.18 HF-rebuild-bg: a store's open never rebuilds its segment tables
//! inline. When the recorded segment index is of another format (or its
//! features are unreadable) and nothing asks for features, the open records
//! the rebuild and returns; the server RETIRES the old tables (renames them,
//! 0.6.18 HF-rebuild-retire) and creates the new ones in one short
//! transaction in the background, then reindexes.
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
//! hff7 dropped the old tables one per transaction: production's first DROP
//! (`history_words_v2`) read the whole table to free its pages and held the
//! writer for over an hour, failing every live append.
//!
//! Revert checks: a store without the meta rebuilt inline, and the step
//! DROPS the old tables instead of renaming them (it frees their pages).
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
        "the legacy token table is gone"
    );
    assert!(
        meta(&store, "segment-index-retired")
            .await
            .expect("retired list")
            .split(',')
            .any(|name| name == "chat_session_tokens_retired"),
        "the legacy token table is retired"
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
    assert_eq!(
        hits.len(),
        RECORDS,
        "every record is found after the rebuild"
    );
}

/// A store whose segment index is of another format, holding
/// [`RECORDS`] records with `word` and a large old `history_words_v2`
/// (`rows` of 2000 B), reopened: the rebuild is pending.
async fn pending_store(
    dir: &std::path::Path,
    conn: &mut sqlx::pool::PoolConnection<sqlx::Any>,
    word: &str,
    rows: i64,
) -> Fts5HistoryStore {
    pending_store_of(dir, conn, word, rows, RECORDS).await
}

/// The word only record `n` holds: zero-padded, since a search matches a
/// word's prefix (`mark6` would find `mark60`).
fn mark(n: usize) -> String {
    format!("mark{n:03}")
}

/// [`pending_store`] with `records` records, created in the order of their
/// ids, each also holding the word [`mark`]`(n)`.
async fn pending_store_of(
    dir: &std::path::Path,
    conn: &mut sqlx::pool::PoolConnection<sqlx::Any>,
    word: &str,
    rows: i64,
    records: usize,
) -> Fts5HistoryStore {
    let path = dir.join("history.sqlite");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open");
    for n in 0..records {
        let doc = document(&session(n), format!("the {word} came at dawn {n} {}", mark(n)));
        store.replace_session_index(&mut *conn, &doc).await.expect("a record");
    }
    sqlx::query("CREATE TABLE history_words_v2 (body BLOB NOT NULL)")
        .execute(store.pool())
        .await
        .expect("old table");
    sqlx::query(&format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows}) \
         INSERT INTO history_words_v2 (body) SELECT randomblob(2000) FROM n"
    ))
    .execute(store.pool())
    .await
    .expect("old rows");
    let recorded = meta(&store, "segment-index").await.expect("segment-index meta");
    assert!(recorded.contains("format=3"), "{recorded}");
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
    store
}

async fn hits(
    store: &Fts5HistoryStore,
    conn: &mut sqlx::pool::PoolConnection<sqlx::Any>,
    word: &str,
) -> usize {
    store
        .search_session_index(
            &mut *conn,
            ORG,
            &SessionIndexQuery {
                query: word.to_string(),
                agent: None,
                limit: 1000,
            },
        )
        .await
        .expect("search")
        .hits
        .len()
}

async fn scalar(store: &Fts5HistoryStore, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(store.pool()).await.expect(sql)
}

async fn retired(store: &Fts5HistoryStore) -> Vec<String> {
    let mut names: Vec<String> = meta(store, "segment-index-retired")
        .await
        .unwrap_or_default()
        .split(',')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    names.sort();
    names
}

/// @tag hub-perf
#[tokio::test]
async fn a_rebuild_retires_the_old_tables_in_one_step_and_frees_no_page() {
    const ROWS: i64 = 2400;
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let drops = ah_local_db::history::rebuild_drops_for_tests();
    let store = pending_store(dir.path(), &mut conn, "kingfisher", ROWS).await;
    assert_eq!(
        ah_local_db::history::rebuild_drops_for_tests() - drops,
        0,
        "the open retired no table: the rebuild is left to the background"
    );
    let tables_before = old_tables(&store).await;
    assert!(tables_before.len() >= 4, "{tables_before:?}");
    let page = scalar(&store, "PRAGMA page_size").await;
    let table_pages = ROWS * 2000 / page;
    let free_before = scalar(&store, "PRAGMA freelist_count").await;

    // ONE step retires every old table and creates the new ones.
    store.reindex_step().await.expect("a step").expect("the table phase ran");
    let freed = scalar(&store, "PRAGMA freelist_count").await - free_before;
    assert!(
        freed * 10 < table_pages,
        "the step freed no page: the old tables were retired, not dropped \
         ({freed} pages freed, the old table has {table_pages})"
    );
    let expected: Vec<String> =
        tables_before.iter().map(|table| format!("{table}_retired")).collect();
    assert_eq!(
        retired(&store).await,
        expected,
        "every old table is listed as retired"
    );
    assert_eq!(
        scalar(&store, "SELECT COUNT(*) FROM history_words_v2_retired").await,
        ROWS,
        "the retired table keeps its rows"
    );
    assert!(
        !old_tables(&store).await.iter().any(|table| table == "history_words_v2"),
        "the old name is free"
    );
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_none());
    assert!(meta(&store, "segment-index").await.expect("meta").contains("format=3"));
    // The new history_segments has its index, under a free name.
    let indexed = scalar(
        &store,
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
         AND tbl_name = 'history_segments' AND name LIKE 'idx_history_segments_org%'",
    )
    .await;
    assert_eq!(indexed, 1, "the new segment table is indexed");

    // A restart keeps it, and the rebuild finishes.
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("restart");
    assert_eq!(
        retired(&store).await,
        expected,
        "the retirement survived the restart"
    );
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
    assert_eq!(hits(&store, &mut conn, "kingfisher").await, RECORDS);
    // Opening again changes nothing.
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("third open");
    assert!(!store.reindex_pending().await.expect("pending"));
    assert_eq!(hits(&store, &mut conn, "kingfisher").await, RECORDS);
}

/// @tag hub-perf
#[tokio::test]
async fn appends_that_arrive_while_the_tables_are_retired_are_all_found() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store(dir.path(), &mut conn, "kingfisher", 400).await;

    // Live writes keep arriving, before, during and after the table phase:
    // a fixed number, spaced out (an unbounded writer of ever newer records
    // would keep the rebuild's cursor chasing it).
    const LIVE_WRITES: usize = 24;
    let appender = {
        let store = store.clone();
        let pool = daemon.pool().clone();
        tokio::spawn(async move {
            let mut conn = pool.acquire().await.expect("appender conn");
            for n in 0..LIVE_WRITES {
                let doc = document(
                    &session(1000 + n),
                    format!("an egret stood in the reeds {n}"),
                );
                store
                    .replace_session_index(&mut conn, &doc)
                    .await
                    .expect("a live write while the tables are retired");
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rebuild");
    tokio::time::timeout(std::time::Duration::from_secs(60), appender)
        .await
        .expect("the live writes ended")
        .expect("appender");
    let written = LIVE_WRITES;
    assert!(!store.reindex_pending().await.expect("pending"));
    assert_eq!(hits(&store, &mut conn, "kingfisher").await, RECORDS);
    assert_eq!(
        hits(&store, &mut conn, "egret").await,
        written,
        "every live write is found after the rebuild"
    );
}

/// @tag hub-perf
#[tokio::test]
async fn a_restart_in_an_uncommitted_drop_or_after_a_failed_retire_resumes() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store(dir.path(), &mut conn, "kingfisher", 400).await;
    let tables_before = old_tables(&store).await;

    // hff7 in the middle of its DROP when the hub restarts: the transaction
    // never commits.
    let mut dropping = store.pool().acquire().await.expect("conn").detach();
    for statement in [
        "BEGIN IMMEDIATE",
        "PRAGMA secure_delete = OFF",
        "DROP TABLE history_words_v2",
    ] {
        sqlx::query(statement).execute(&mut dropping).await.expect(statement);
    }
    sqlx::Connection::close(dropping).await.expect("the restart");
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("restart");
    assert_eq!(
        old_tables(&store).await,
        tables_before,
        "the uncommitted drop rolled back"
    );
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_some());

    // A step that fails after renaming a table: it rolls back whole.
    let drops = ah_local_db::history::rebuild_drops_for_tests();
    ah_local_db::history::fail_next_rebuild_drop_for_tests();
    assert!(store.reindex_step().await.is_err(), "the injected failure");
    assert_eq!(ah_local_db::history::rebuild_drops_for_tests(), drops);
    assert_eq!(
        old_tables(&store).await,
        tables_before,
        "the failed step renamed nothing"
    );
    assert!(retired(&store).await.is_empty());
    assert!(meta(&store, "segment-index-rebuild-pending").await.is_some());

    // A restart after it, and the rebuild finishes.
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("second restart");
    store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rebuild");
    let expected: Vec<String> =
        tables_before.iter().map(|table| format!("{table}_retired")).collect();
    assert_eq!(retired(&store).await, expected);
    assert!(!store.reindex_pending().await.expect("pending"));
    assert_eq!(hits(&store, &mut conn, "kingfisher").await, RECORDS);
}

/// @tag hub-perf
#[tokio::test]
async fn the_reindex_honours_the_pacing_a_server_sets() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store(dir.path(), &mut conn, "kingfisher", 100).await;
    // The table phase first, unpaced: it indexes no record.
    store.reindex_step().await.expect("a step").expect("the table phase ran");

    // Four records a second: the batch of RECORDS (8) and its pause take at
    // least two seconds.
    ah_local_db::history::set_reindex_pacing(ah_local_db::history::ReindexPacing {
        duty: 0,
        records_per_sec: Some(4.0),
        window: None,
    });
    let started = std::time::Instant::now();
    let report = store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rebuild");
    let took = started.elapsed();
    ah_local_db::history::set_reindex_pacing(ah_local_db::history::DEFAULT_REINDEX_PACING);
    assert_eq!(report.records, RECORDS as u64);
    assert!(
        took >= std::time::Duration::from_millis(1900),
        "the reindex honours its record rate: {RECORDS} records at 4/s took {took:?}"
    );
    assert_eq!(hits(&store, &mut conn, "kingfisher").await, RECORDS);
}

const QUICK_RETRY: ah_local_db::history::ReindexRetry = ah_local_db::history::ReindexRetry {
    first: std::time::Duration::from_millis(10),
    max: std::time::Duration::from_millis(40),
};

/// @tag hub-perf
#[tokio::test]
async fn a_reindex_retries_pool_timeouts_and_finishes() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store(dir.path(), &mut conn, "kingfisher", 100).await;
    // The table phase, then two pool timeouts where the first batch runs.
    store.reindex_step().await.expect("a step").expect("the table phase ran");
    ah_local_db::history::fail_next_reindex_batches_for_tests(&[true, true]);
    let mut retries = Vec::new();
    let mut done_seen = Vec::new();
    let report = store
        .finish_reindex_retrying(
            || std::future::ready(()),
            |total| done_seen.push(total.records),
            QUICK_RETRY,
            |attempt, delay, error| retries.push((attempt, delay, error.to_string())),
        )
        .await
        .expect("the reindex retried past two pool timeouts");
    assert_eq!(retries.len(), 2, "{retries:?}");
    assert_eq!(retries[0].0, 1);
    assert_eq!(
        retries[1].1,
        std::time::Duration::from_millis(20),
        "the delay doubles"
    );
    assert_eq!(report.records, RECORDS as u64);
    assert_eq!(
        done_seen.last().copied(),
        Some(RECORDS as u64),
        "the gauges keep moving"
    );
    assert!(!store.reindex_pending().await.expect("pending"));
    assert_eq!(hits(&store, &mut conn, "kingfisher").await, RECORDS);
}

/// @tag hub-perf
#[tokio::test]
async fn a_reindex_stops_on_an_error_that_is_not_transient() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store(dir.path(), &mut conn, "kingfisher", 100).await;
    store.reindex_step().await.expect("a step").expect("the table phase ran");
    ah_local_db::history::fail_next_reindex_batches_for_tests(&[false]);
    let mut retries = 0;
    let result = store
        .finish_reindex_retrying(
            || std::future::ready(()),
            |_| {},
            QUICK_RETRY,
            |_, _, _| retries += 1,
        )
        .await;
    assert!(
        result.is_err(),
        "an error that is not transient stops the reindex"
    );
    assert_eq!(retries, 0);
    assert!(
        store.reindex_pending().await.expect("pending"),
        "the cursor stays for the next open"
    );
}

/// @tag hub-perf
#[tokio::test]
async fn a_cancelled_begin_leaves_no_pooled_connection_in_a_transaction() {
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("history.sqlite");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open");
    // Another writer holds the write lock.
    let mut holder = store.pool().acquire().await.expect("holder").detach();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut holder)
        .await
        .expect("hold the lock");
    // A write transaction's begin waits for it, and its caller gives up.
    let waited = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        ah_local_db::history::begin_write_transaction_for_tests(store.pool()),
    )
    .await;
    assert!(
        waited.is_err(),
        "the begin waited for the lock and was cancelled"
    );
    // The lock is released: a begin still running on a pooled connection
    // would now take it.
    sqlx::query("COMMIT").execute(&mut holder).await.expect("release");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let max = store.pool().options().get_max_connections() as usize;
    let mut pooled = Vec::new();
    for _ in 0..max {
        pooled.push(store.pool().acquire().await.expect("a pooled connection"));
    }
    for conn in &mut pooled {
        let began = sqlx::query("BEGIN").execute(&mut **conn).await;
        assert!(
            began.is_ok(),
            "no pooled connection holds a transaction after a cancelled BEGIN: {began:?}"
        );
        sqlx::query("ROLLBACK").execute(&mut **conn).await.expect("rollback");
    }
    drop(pooled);
    // And nothing holds the write lock.
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ah_local_db::history::begin_write_transaction_for_tests(store.pool()),
    )
    .await
    .expect("the write lock is free")
    .expect("a write transaction");
}

/// The rebuild's records batch (`REBUILD_BATCH_RECORDS`).
const BATCH: usize = 64;

/// 0.6.18 HF-reindex-order (hub-perf-lead, Build G (c)): a rebuild walks the
/// records newest first, by creation order (descending rowid), so the
/// sessions created last are searchable first. Production's 10,500-record
/// walk went by session id, an order unrelated to age.
///
/// Here 70 records are created in the order of their ids; the first batch
/// after the table phase indexes the 64 created last and none of the 6
/// created first, and the rebuild then finishes with every record.
///
/// Revert check: the new walk's cursor starts as an ascending one, and the
/// first batch holds the OLDEST records.
/// @tag hub-perf
#[tokio::test]
async fn a_rebuild_indexes_the_newest_records_first() {
    const MANY: usize = BATCH + 6;
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store_of(dir.path(), &mut conn, "plover", 10, MANY).await;
    store.reindex_step().await.expect("a step").expect("the table phase ran");
    assert_eq!(
        meta(&store, "segment-index-rebuild-cursor").await.as_deref(),
        Some("n:"),
        "a new rebuild starts its walk at the newest record"
    );
    assert_eq!(store.reindex_records_left().await.expect("left"), MANY as u64);

    let first = store.reindex_step().await.expect("a batch").expect("a batch ran");
    assert_eq!(first.records, BATCH as u64, "{first:?}");
    let newest = hits(&store, &mut conn, &mark(MANY - 1)).await;
    let last_in_batch = hits(&store, &mut conn, &mark(MANY - BATCH)).await;
    let oldest = hits(&store, &mut conn, &mark(0)).await;
    let just_before = hits(&store, &mut conn, &mark(MANY - BATCH - 1)).await;
    assert_eq!(
        (newest, last_in_batch, oldest, just_before),
        (1, 1, 0, 0),
        "the first batch holds the {BATCH} newest records, newest first (hits for the newest, \
         the batch's oldest, the oldest record, the one just before the batch)"
    );
    let cursor = meta(&store, "segment-index-rebuild-cursor").await.expect("cursor");
    assert!(cursor.starts_with("n:") && cursor.len() > 2, "{cursor}");
    assert_eq!(store.reindex_records_left().await.expect("left"), (MANY - BATCH) as u64);

    let rest = store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rest");
    assert_eq!(rest.records, (MANY - BATCH) as u64, "{rest:?}");
    assert!(!store.reindex_pending().await.expect("pending"));
    for n in [0, MANY - BATCH - 1, MANY - 1] {
        assert_eq!(hits(&store, &mut conn, &mark(n)).await, 1, "{}", mark(n));
    }
    assert_eq!(hits(&store, &mut conn, "plover").await, MANY);
}

/// 0.6.18 HF-reindex-order: a rebuild an older build started (cursor
/// `r:<session id>`, ascending session id) resumes in its own order,
/// unchanged: production's rebuild in progress keeps its place.
///
/// Here the cursor is set past the first 10 of 70 records: the next batch
/// indexes the 60 after it, in id order, and none before it; the cursor
/// stays an ascending one.
///
/// Revert check: an `r:` cursor read as a newest-first one, and the
/// records before it are indexed.
/// @tag hub-perf
#[tokio::test]
async fn a_rebuild_an_older_build_started_resumes_in_its_own_order() {
    const MANY: usize = BATCH + 6;
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store_of(dir.path(), &mut conn, "avocet", 10, MANY).await;
    store.reindex_step().await.expect("a step").expect("the table phase ran");
    let resume_after = session(9);
    sqlx::query("UPDATE history_meta SET value = ? WHERE key = 'segment-index-rebuild-cursor'")
        .bind(format!("r:{resume_after}"))
        .execute(store.pool())
        .await
        .expect("an older build's cursor");
    assert_eq!(
        store.reindex_records_left().await.expect("left"),
        (MANY - 10) as u64,
        "records left after an older build's cursor"
    );

    let batch = store.reindex_step().await.expect("a batch").expect("a batch ran");
    assert_eq!(
        batch.records,
        (MANY - 10) as u64,
        "the batch resumes after the cursor: {batch:?}"
    );
    assert_eq!(
        meta(&store, "segment-index-rebuild-cursor").await.as_deref(),
        Some(format!("r:{}", session(MANY - 1)).as_str()),
        "the walk stays ascending by session id"
    );
    assert_eq!(hits(&store, &mut conn, &mark(9)).await, 0, "a record before the cursor");
    assert_eq!(hits(&store, &mut conn, &mark(10)).await, 1, "the first after it");
    assert_eq!(hits(&store, &mut conn, &mark(MANY - 1)).await, 1);
}

/// 0.6.18 HF-reindex-window (hub-perf-lead, Build G (e)): with a window set
/// (`window=HH:MM-HH:MM`, UTC), the background reindex starts no batch
/// outside it, the table phase included, and goes on once the window
/// allows.
///
/// Here the window opens two hours from now: for two seconds nothing runs;
/// once the pacing has no window the rebuild finishes.
///
/// Revert check: the reindex loop does not wait for the window, and the
/// rebuild runs at once.
/// @tag hub-perf
#[tokio::test]
async fn the_reindex_waits_for_its_window() {
    use chrono::Timelike as _;
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = std::sync::Arc::new(pending_store(dir.path(), &mut conn, "stilt", 10).await);
    let now = chrono::Utc::now();
    let minute = now.hour() * 60 + now.minute();
    let window = ah_local_db::history::ReindexWindow {
        start: u16::try_from((minute + 120) % 1440).expect("minute"),
        end: u16::try_from((minute + 180) % 1440).expect("minute"),
    };
    assert!(!window.wait_now().is_zero(), "now is outside {}", window.render());
    ah_local_db::history::set_reindex_pacing(ah_local_db::history::ReindexPacing {
        window: Some(window),
        ..ah_local_db::history::DEFAULT_REINDEX_PACING
    });
    let steps = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let task = {
        let store = std::sync::Arc::clone(&store);
        let steps = std::sync::Arc::clone(&steps);
        tokio::spawn(async move {
            store
                .finish_reindex_in_turns(
                    || std::future::ready(()),
                    move |_| {
                        steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    },
                )
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let outside = steps.load(std::sync::atomic::Ordering::SeqCst);
    let pending_outside = meta(&store, "segment-index-rebuild-pending").await.is_some();
    ah_local_db::history::set_reindex_pacing(ah_local_db::history::DEFAULT_REINDEX_PACING);
    let report = tokio::time::timeout(std::time::Duration::from_secs(60), task)
        .await
        .expect("the rebuild goes on once the window allows")
        .expect("the task")
        .expect("the rebuild");
    assert_eq!(
        (outside, pending_outside),
        (0, true),
        "outside its window the reindex started no step (steps, the table phase still pending)"
    );
    assert_eq!(report.records, RECORDS as u64);
    assert_eq!(hits(&store, &mut conn, "stilt").await, RECORDS);
}

/// 0.6.18 HF-reindex-order, opt-in (hub-perf-lead, 2026-12-04): a server
/// started with `restart=newest` restarts a rebuild an older build left
/// ascending (`r:`) as a newest-first walk from the top; the records it had
/// passed are indexed again. A walk newest first already is left as it is.
/// Without the opt-in the `r:` walk resumes unchanged
/// (`a_rebuild_an_older_build_started_resumes_in_its_own_order`).
///
/// Revert check: the restart keeps the old cursor, and the walk goes on
/// ascending.
/// @tag hub-perf
#[tokio::test]
async fn the_newest_first_opt_in_restarts_an_older_builds_walk_from_the_top() {
    const MANY: usize = BATCH + 6;
    let _counters = COUNTERS.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = pending_store_of(dir.path(), &mut conn, "godwit", 10, MANY).await;
    store.reindex_step().await.expect("a step").expect("the table phase ran");
    let old = format!("r:{}", session(9));
    sqlx::query("UPDATE history_meta SET value = ? WHERE key = 'segment-index-rebuild-cursor'")
        .bind(&old)
        .execute(store.pool())
        .await
        .expect("an older build's cursor");

    let restarted = store.restart_reindex_newest_first().await.expect("the restart");
    assert_eq!(
        meta(&store, "segment-index-rebuild-cursor").await.as_deref(),
        Some("n:"),
        "the opt-in restarts the walk at the newest record"
    );
    assert_eq!(restarted, Some((old, 10)), "the old cursor and the records it had passed");
    let first = store.reindex_step().await.expect("a batch").expect("a batch ran");
    assert_eq!(first.records, BATCH as u64, "{first:?}");
    assert_eq!(
        (
            hits(&store, &mut conn, &mark(MANY - 1)).await,
            hits(&store, &mut conn, &mark(0)).await,
        ),
        (1, 0),
        "the restarted walk indexes the newest first"
    );
    // Newest first already: nothing changes.
    let cursor = meta(&store, "segment-index-rebuild-cursor").await;
    assert_eq!(store.restart_reindex_newest_first().await.expect("again"), None);
    assert_eq!(meta(&store, "segment-index-rebuild-cursor").await, cursor);
    store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rest");
    assert_eq!(hits(&store, &mut conn, "godwit").await, MANY);
    assert_eq!(store.restart_reindex_newest_first().await.expect("finished"), None);
}
