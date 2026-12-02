// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 0.6.18 HF-history-wal: the segment-format upgrade DEFERS records too large
//! to rebuild in one transaction (`UPGRADE_RECORD_MAX_FRAME_BYTES`, measured
//! by the stored payload frame's size, nothing decoded).
//!
//! On production the upgrade rebuilt each record whole in one transaction,
//! to keep it in one format at a time. A giant session's record made a
//! multi-gigabyte write transaction that never committed before the hub
//! restarted. It held `history.sqlite`'s write lock for the process's life
//! (every other history write failed behind it) and grew the WAL ~8.6 GiB/h.
//! Proved here, with a small fixture under a lowered limit:
//!
//! - the background pass rebuilds the small records and leaves the giant in
//!   the previous format (deferred), and keeps the previous format's tables;
//! - the giant is still found by its words (the previous word table) and the
//!   small ones by theirs;
//! - an append to the giant writes its new segment in the previous format:
//!   no whole-record rebuild, and the giant is never split across formats.
//!
//! Revert check: no deferral (`deferred_for_size` always false), and the pass
//! rebuilds the giant in its one transaction (`deferred` is 0).
//!
//! CRITICAL SAFETY: invented fixtures in a temporary directory; a fixed test
//! key.

use ah_local_db::history::{Fts5HistoryStore, SessionIndexStore};
use ah_local_db::{
    Database, IndexedTurnKind, PoolConfig, SessionIndexAppend, SessionIndexDocument,
    SessionIndexEntry, SessionIndexMetadata, SessionIndexQuery,
};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const KEY: [u8; 32] = [0x6C; 32];
const ORG: &str = "00000000-0000-0000-0000-000000000000";
const SMALL: usize = 12;
const GIANT: &str = "00000000-0000-4000-8000-0000000000ff";

fn session(n: usize) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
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

async fn hits(
    store: &Fts5HistoryStore,
    conn: &mut sqlx::AnyConnection,
    query: &str,
) -> Vec<String> {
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
        .expect("search")
        .hits
        .into_iter()
        .map(|hit| hit.session_id)
        .collect()
}

/// The formats of `key`'s segments.
async fn formats_of(store: &Fts5HistoryStore, key: &str) -> Vec<i64> {
    sqlx::query("SELECT DISTINCT format FROM history_segments WHERE session_id = ? ORDER BY format")
        .bind(key)
        .fetch_all(store.pool())
        .await
        .expect("formats")
        .iter()
        .map(|row| row.get::<i64, _>("format"))
        .collect()
}

async fn frame_bytes(store: &Fts5HistoryStore, key: &str) -> i64 {
    sqlx::query_scalar("SELECT length(payload_frame) FROM chat_sessions WHERE session_id = ?")
        .bind(key)
        .fetch_one(store.pool())
        .await
        .expect("frame size")
}

/// @tag hub-perf
#[tokio::test]
async fn a_giant_record_is_deferred_by_the_upgrade_and_by_its_appends() {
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
    for n in 0..SMALL {
        let doc = document(&session(n), vec![format!("the zebra crossed road {n}")]);
        store.replace_session_index(&mut conn, &doc).await.expect("small entry");
    }
    let mut giant: Vec<String> = (0..400).map(varied).collect();
    giant.push("an albatross over the harbour".to_string());
    store
        .replace_session_index(&mut conn, &document(GIANT, giant))
        .await
        .expect("giant entry");
    store
        .rewrite_in_previous_segment_format_for_tests()
        .await
        .expect("previous format");
    drop(store);

    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    assert!(store.segment_upgrade_pending().await.expect("pending"));
    // The limit between the small records' frames and the giant's.
    let mut small_max = 0;
    for n in 0..SMALL {
        small_max = small_max.max(frame_bytes(&store, &session(n)).await);
    }
    let giant_bytes = frame_bytes(&store, GIANT).await;
    assert!(giant_bytes > small_max * 4, "{giant_bytes} vs {small_max}");
    ah_local_db::history::set_upgrade_record_max_frame_bytes_for_tests(
        (small_max + giant_bytes) / 2,
    );

    let total = store.finish_segment_upgrade().await.expect("the upgrade pass");
    assert_eq!(
        (total.records, total.deferred),
        (SMALL as u64, 1),
        "the giant is deferred, not rebuilt in one transaction; the rest are rebuilt: {total:?}"
    );
    assert_eq!(
        formats_of(&store, GIANT).await,
        vec![2],
        "the giant stays in format 2"
    );
    for n in 0..SMALL {
        assert_eq!(
            formats_of(&store, &session(n)).await,
            vec![3],
            "{n} rebuilt"
        );
    }
    assert!(
        store.segment_upgrade_pending().await.expect("pending"),
        "the previous format's tables stay while the giant is in it"
    );
    assert_eq!(store.segment_upgrade_records_left().await.expect("left"), 1);

    // Searches find both: the giant by its format-2 words.
    assert_eq!(
        hits(&store, &mut conn, "albatross").await,
        vec![GIANT.to_string()]
    );
    assert_eq!(hits(&store, &mut conn, "zebra").await.len(), SMALL);

    // An append to the giant: written in format 2, no whole-record rebuild.
    let append = SessionIndexAppend {
        org_id: ORG.to_string(),
        session_id: GIANT.to_string(),
        metadata: SessionIndexMetadata {
            title: format!("Fixture {GIANT}"),
            agent: "codex".to_string(),
            created_at: "2026-11-01T10:00:00Z".to_string(),
            updated_at: "2026-11-03T11:00:00Z".to_string(),
            ..SessionIndexMetadata::default()
        },
        entries: vec![SessionIndexEntry {
            event_idx: Some(402),
            kind: IndexedTurnKind::UserMessage,
            text: "a pelican landed on the quay".to_string(),
            created_at: None,
        }],
        urls: Vec::new(),
        source_seq: 2,
    };
    store
        .append_session_index_retrying(&daemon, &append, 3)
        .await
        .expect("append to the giant");
    assert_eq!(
        formats_of(&store, GIANT).await,
        vec![2],
        "the giant's append stays in format 2: never split, never rebuilt whole"
    );
    assert_eq!(
        hits(&store, &mut conn, "pelican").await,
        vec![GIANT.to_string()]
    );
    assert_eq!(
        hits(&store, &mut conn, "albatross").await,
        vec![GIANT.to_string()]
    );

    // A second pass is a cheap no-op on the giant: still deferred, tables kept.
    let again = store.finish_segment_upgrade().await.expect("again");
    assert_eq!((again.records, again.deferred), (0, 1), "{again:?}");
}

/// 0.6.18 HF-history-wal (hub-perf-lead's check (c)): the catch-up's
/// BATCHED full rebuild (`replace_session_index_in_batches`, what a stale
/// entry gets after the stopgap) never rebuilds a format-2 record WHOLE in
/// one transaction. It removes the old segments a committed batch at a time
/// (all format 2, so never a split record), then writes the new ones in
/// format 3, a batch at a time. That holds for a deferred giant and for a
/// multi-batch record under the size limit. Before, the first removal
/// batch of any multi-batch format-2 record counted as a partial removal and
/// rebuilt the whole record first, in that batch's one transaction.
///
/// Revert check: the removal's "every segment" test bounded by the batch's
/// limit again (`limit >= rows.len() && ...`), and the mid-size record is
/// rebuilt whole in one transaction.
///
/// @tag hub-perf
#[tokio::test]
async fn the_catch_ups_batched_rebuild_never_rebuilds_a_record_whole() {
    const MID: &str = "00000000-0000-4000-8000-0000000000fe";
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
    store
        .replace_session_index(
            &mut conn,
            &document(&session(0), vec!["the zebra crossed".to_string()]),
        )
        .await
        .expect("small entry");
    let giant_texts = |extra: Option<&str>| {
        let mut texts: Vec<String> = (0..400).map(varied).collect();
        texts.push("an albatross over the harbour".to_string());
        texts.extend(extra.map(str::to_string));
        texts
    };
    let mid_texts = |extra: Option<&str>| {
        let mut texts: Vec<String> = (1_000..1_120).map(varied).collect();
        texts.push("a cormorant on the breakwater".to_string());
        texts.extend(extra.map(str::to_string));
        texts
    };
    store
        .replace_session_index(&mut conn, &document(GIANT, giant_texts(None)))
        .await
        .expect("giant entry");
    store
        .replace_session_index(&mut conn, &document(MID, mid_texts(None)))
        .await
        .expect("mid entry");
    store
        .rewrite_in_previous_segment_format_for_tests()
        .await
        .expect("previous format");
    drop(store);
    let store = Fts5HistoryStore::open(&path, SymmetricKey::from_bytes(KEY))
        .await
        .expect("reopen");
    let small = frame_bytes(&store, &session(0)).await;
    let giant_bytes = frame_bytes(&store, GIANT).await;
    let mid_bytes = frame_bytes(&store, MID).await;
    let limit = (mid_bytes + giant_bytes) / 2;
    assert!(small < mid_bytes && mid_bytes < limit && limit < giant_bytes);
    ah_local_db::history::set_upgrade_record_max_frame_bytes_for_tests(limit);
    let segments: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM history_segments WHERE session_id = ?")
            .bind(MID)
            .fetch_one(store.pool())
            .await
            .expect("mid segments");
    assert!(
        segments > 1,
        "the mid-size record spans several segments: {segments}"
    );

    let before = ah_local_db::history::whole_record_rebuilds_for_tests();
    for (id, texts) in [
        (GIANT, giant_texts(Some("a puffin on the cliff"))),
        (MID, mid_texts(Some("a puffin on the cliff"))),
    ] {
        let prepared = store.prepare_session_index(&document(id, texts)).expect("prepared");
        // The smallest batches: one segment per transaction.
        store
            .replace_session_index_in_batches(&daemon, &prepared, 1)
            .await
            .expect("batched rebuild");
    }
    assert_eq!(
        ah_local_db::history::whole_record_rebuilds_for_tests() - before,
        0,
        "no format-2 record is rebuilt whole in one transaction by the batched rebuild"
    );
    assert_eq!(
        formats_of(&store, GIANT).await,
        vec![3],
        "the giant is written in format 3, a batch at a time"
    );
    assert_eq!(formats_of(&store, MID).await, vec![3]);
    assert_eq!(
        hits(&store, &mut conn, "albatross").await,
        vec![GIANT.to_string()]
    );
    assert_eq!(
        hits(&store, &mut conn, "cormorant").await,
        vec![MID.to_string()]
    );
    let mut puffins = hits(&store, &mut conn, "puffin").await;
    puffins.sort();
    assert_eq!(puffins, vec![MID.to_string(), GIANT.to_string()]);
}
