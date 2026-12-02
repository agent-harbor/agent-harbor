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
//! Revert checks: the open rebuilds inline (it drops tables), and the drops
//! run in one transaction (one step drops them all).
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
