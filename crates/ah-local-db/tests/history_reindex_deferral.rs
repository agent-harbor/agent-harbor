// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 0.6.18 HF-reindex: an interrupted rebuild of `history.sqlite`'s segment
//! tables is finished in the BACKGROUND, a bounded transaction at a time, and
//! a record too large for one transaction is DEFERRED with the cursor moved
//! past it.
//!
//! On production every history open since 2026-12-01 resumed such a rebuild
//! inline. Its batch selected `org_id` and `payload_frame` of 64 records at
//! once; `org_id` is `chat_sessions`' last column, after the inline frames,
//! so the query read each row's whole overflow chain, a giant's gigabytes
//! among them, inside the rebuild's write transaction. It never committed
//! before the hub restarted, the cursor never moved, and no open returned.
//!
//! Proved here with small fixtures under a lowered size limit:
//!
//! - the open leaves the rebuild to the background: it decodes no record;
//! - the background rebuild indexes the small records, defers the giant
//!   (never decoded), and clears its cursor;
//! - a rebuild stopped after one batch resumes past the giant.
//!
//! Revert checks: no deferral (the giant is decoded), and the open resuming
//! the rebuild inline (it decodes records).
//!
//! CRITICAL SAFETY: invented fixtures in a temporary directory; a fixed test
//! key.

use ah_local_db::history::{Fts5HistoryStore, SessionIndexStore};
use ah_local_db::{
    Database, IndexedTurnKind, PoolConfig, SessionIndexDocument, SessionIndexEntry,
    SessionIndexMetadata,
};
use ah_vault_crypto::SymmetricKey;

const KEY: [u8; 32] = [0x6D; 32];
const ORG: &str = "00000000-0000-0000-0000-000000000000";
const CURSOR: &str = "segment-index-rebuild-cursor";

/// The size limit is process-wide: the tests that lower it take turns.
static LIMIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn session(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

/// The giant sorts between `session(5)` and `session(6)`: inside the first
/// batch of 64.
fn giant() -> String {
    format!("{}g", session(5))
}

fn document(session_id: &str, texts: Vec<String>) -> SessionIndexDocument {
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
        entries: texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| SessionIndexEntry {
                event_idx: Some(u32::try_from(i + 1).expect("small")),
                kind: IndexedTurnKind::UserMessage,
                text,
                created_at: None,
            })
            .collect(),
        urls: Vec::new(),
        source_seq: 1,
    }
}

/// Words that do not compress away: the giant's frame must be large.
fn varied(n: usize) -> String {
    (0..60)
        .map(|i| format!("w{:x}", (n * 7919 + i * 104_729) % 1_000_003))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn frame_bytes(store: &Fts5HistoryStore, key: &str) -> i64 {
    sqlx::query_scalar("SELECT length(payload_frame) FROM chat_sessions WHERE session_id = ?")
        .bind(key)
        .fetch_one(store.pool())
        .await
        .expect("frame size")
}

async fn cursor(store: &Fts5HistoryStore) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM history_meta WHERE key = ?")
        .bind(CURSOR)
        .fetch_optional(store.pool())
        .await
        .expect("cursor")
}

/// A store with `small` small records and the giant, its rebuild
/// interrupted before the first batch (the cursor recorded, empty), and the
/// size limit between the small frames and the giant's. Returns the path.
async fn interrupted_store(dir: &std::path::Path, small: usize) -> std::path::PathBuf {
    let path = dir.join("history.sqlite");
    let daemon = Database::open_sqlite_path(&dir.join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("daemon.sqlite");
    let mut conn = daemon.pool().acquire().await.expect("conn");
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("open");
    for n in 0..small {
        let doc = document(&session(n), vec![format!("the zebra crossed road {n}")]);
        store.replace_session_index(&mut conn, &doc).await.expect("small entry");
    }
    let mut texts: Vec<String> = (0..400).map(varied).collect();
    texts.push("an albatross over the harbour".to_string());
    store
        .replace_session_index(&mut conn, &document(&giant(), texts))
        .await
        .expect("giant entry");
    let small_max = frame_bytes(&store, &session(0)).await;
    let giant_bytes = frame_bytes(&store, &giant()).await;
    assert!(giant_bytes > small_max * 4, "{giant_bytes} vs {small_max}");
    ah_local_db::history::set_upgrade_record_max_frame_bytes_for_tests(
        (small_max * 2 + giant_bytes) / 3,
    );
    // The rebuild, interrupted before its first batch.
    sqlx::query("INSERT OR REPLACE INTO history_meta (key, value) VALUES (?, '')")
        .bind(CURSOR)
        .execute(store.pool())
        .await
        .expect("record the rebuild cursor");
    path
}

/// @tag hub-perf
#[tokio::test]
async fn an_interrupted_rebuild_is_finished_in_the_background_without_its_giant() {
    const SMALL: usize = 12;
    let _limit = LIMIT.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = interrupted_store(dir.path(), SMALL).await;

    // The open (a restarted server's) leaves the rebuild alone.
    let before = ah_local_db::history::reindex_decodes_for_tests();
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    assert_eq!(
        ah_local_db::history::reindex_decodes_for_tests() - before,
        0,
        "the open decoded no record: the rebuild is left to the background"
    );
    assert!(store.reindex_pending().await.expect("pending"));
    assert_eq!(
        store.reindex_records_left().await.expect("left"),
        SMALL as u64 + 1
    );

    // The background rebuild: the small records indexed, the giant deferred.
    let mut steps = 0;
    let total = store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| steps += 1)
        .await
        .expect("the rebuild");
    assert_eq!(
        (total.records, total.deferred),
        (SMALL as u64, 1),
        "the giant is deferred by the rebuild, never decoded; the rest are indexed: {total:?}"
    );
    assert_eq!(
        ah_local_db::history::reindex_decodes_for_tests() - before,
        SMALL as u64,
        "only the small records were decoded"
    );
    assert_eq!(
        total.deferred_bytes,
        u64::try_from(frame_bytes(&store, &giant()).await).expect("size"),
        "the deferred bytes are the giant's stored frame"
    );
    assert!(steps >= 1);
    assert!(
        !store.reindex_pending().await.expect("pending"),
        "the cursor is cleared"
    );
    ah_local_db::history::set_upgrade_record_max_frame_bytes_for_tests(8 << 20);
}

/// @tag hub-perf
#[tokio::test]
async fn a_stopped_rebuild_resumes_past_its_giant() {
    // More than one batch of 64: the giant is in the first.
    const SMALL: usize = 70;
    let _limit = LIMIT.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = interrupted_store(dir.path(), SMALL).await;
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    let before = ah_local_db::history::reindex_decodes_for_tests();

    // One committed batch, then the server stops.
    let first = store.reindex_step().await.expect("one batch").expect("a batch ran");
    assert_eq!(
        first.deferred, 1,
        "the giant is in the first batch: {first:?}"
    );
    let after_first = cursor(&store).await.expect("the cursor after one batch");
    assert!(
        after_first.strip_prefix("r:").is_some_and(|id| id > giant().as_str()),
        "the cursor moved past the giant: {after_first}"
    );
    drop(store);

    // The restarted server resumes beyond it.
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("restart");
    assert_eq!(cursor(&store).await.as_deref(), Some(after_first.as_str()));
    let rest = store
        .finish_reindex_in_turns(|| std::future::ready(()), |_| {})
        .await
        .expect("the rest of the rebuild");
    assert_eq!(rest.deferred, 0, "the giant is not met again: {rest:?}");
    assert_eq!(
        first.records + rest.records,
        SMALL as u64,
        "every small record is indexed once"
    );
    assert_eq!(
        ah_local_db::history::reindex_decodes_for_tests() - before,
        SMALL as u64,
        "the giant was never decoded"
    );
    assert!(!store.reindex_pending().await.expect("pending"));
    ah_local_db::history::set_upgrade_record_max_frame_bytes_for_tests(8 << 20);
}
