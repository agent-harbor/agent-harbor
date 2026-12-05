// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS30, SDS-AREQ13: search is served by FTS5 inside the encrypted
//! databases, and the blind indices are dropped
//! (`specs/Encrypted-Chat-History-Database.md` § "Dropping the blind indices
//! (SDS30)", and § "Converting an existing database is a gated step" for how
//! the retired tables leave `daemon.sqlite`).
//!
//! - A chat-history search answers from the FTS5 segment index alone: a word
//!   past the blind index's per-session cap (`MAX_WORDS_PER_SESSION`
//!   distinct words), which the blind index never held, is found.
//! - Opening `daemon.sqlite` and the chat-history store creates none of the
//!   retired tables (`chat_blind_index`, `chat_fts_snapshots`,
//!   `history_blind_index`).
//! - The retired tables an older build left are dropped when they are small
//!   and left in place, with their size reported, when they are not
//!   (SDS-AREQ14: no long implicit step at start).
//!
//! CRITICAL SAFETY: every database is an invented fixture in a temporary
//! directory and the master key a fixed test constant; no test reaches an OS
//! credential store. No mocks: real SQLCipher files.

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSearchQuery,
    ChatSessionAccount, ChatSurface, ChatTurn, EncryptedChatHistoryStore, MAX_WORDS_PER_SESSION,
    RETIRED_BLIND_INDEX_TABLES, RetiredBlindIndexTables, UpsertChatSessionRequest,
    drop_retired_blind_index_tables,
};
use ah_local_db::history::{ChatSessionStore, Fts5HistoryStore, history_database_key};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;

const MASTER_KEY: [u8; 32] = [0x3e; 32];
const PAST_THE_CAP: &str = "quokkasentinelzephyr";

/// The tables of `pool`'s database that are among the retired ones.
async fn retired_tables_present(pool: &sqlx::AnyPool) -> Vec<String> {
    let mut present = Vec::new();
    for table in RETIRED_BLIND_INDEX_TABLES {
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(*table)
        .fetch_one(pool)
        .await
        .expect("read the schema");
        if found > 0 {
            present.push((*table).to_string());
        }
    }
    present
}

/// A chat whose first turn holds more distinct words than the blind index
/// kept per session, and whose last turn holds [`PAST_THE_CAP`].
fn long_chat() -> UpsertChatSessionRequest {
    let filler: Vec<String> =
        (0..MAX_WORDS_PER_SESSION + 500).map(|n| format!("filler{n:05}word")).collect();
    let turn = |index: u32, role, content: String| ChatTurn {
        turn_index: index,
        role,
        content,
        created_at: Some("2026-12-01T10:00:00+00:00".to_string()),
        model: None,
        citations: Vec::new(),
    };
    UpsertChatSessionRequest {
        session_id: "chat-long-1".to_string(),
        provider: "chatgpt".to_string(),
        profile_name: "fixture-profile".to_string(),
        provider_conversation_id: Some("conv-long-1".to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-12-01T09:00:00Z".to_string(),
        updated_at: "2026-12-01T10:00:00Z".to_string(),
        payload: ChatConversationPayload {
            title: "A long invented conversation".to_string(),
            provider_url: None,
            model: Some("fixture-model".to_string()),
            turns: vec![
                turn(0, ChatRole::User, filler.join(" ")),
                turn(
                    1,
                    ChatRole::Assistant,
                    format!("and at the very end {PAST_THE_CAP}"),
                ),
            ],
            extra_metadata: Default::default(),
        },
        source: None,
        // A backfilled chat names its provider account (the sync state's
        // invariant, specs/Chat-History-Sync-State.md §4.4).
        account: Some(ChatSessionAccount {
            account_key: "id:user-FixtureLongChatAccount01".to_string(),
            label: None,
        }),
    }
}

/// SDS-AREQ13: a chat-history search answers from the FTS5 segment index,
/// not by the blind index's token rule, so a word the blind index never held
/// (past its per-session cap) is found.
#[tokio::test]
async fn a_chat_history_search_finds_a_word_past_the_blind_index_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_db =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        state_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the sync state");
    let store = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite")
    .with_sync_state(sync)
    .await
    .expect("attach the sync state");
    store.upsert_session(&long_chat()).await.expect("write the chat");

    let hits = ChatSessionStore::search(
        &store,
        &ChatSearchQuery {
            query: PAST_THE_CAP.to_string(),
            limit: 10,
            ..Default::default()
        },
    )
    .await
    .expect("search");
    assert_eq!(
        hits.iter().map(|hit| hit.session_id.as_str()).collect::<Vec<_>>(),
        ["chat-long-1"],
        "the word past the old cap is found"
    );
}

/// SDS-AREQ13: opening `daemon.sqlite` and the chat-history store over it
/// creates none of the retired blind-index tables.
#[tokio::test]
async fn opening_the_store_creates_no_blind_index_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let _store = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the store");
    assert_eq!(
        retired_tables_present(db.pool()).await,
        Vec::<String>::new(),
        "no retired table is created"
    );
}

/// The retired tables an older build left (a fresh `daemon.sqlite` already
/// has an empty `chat_blind_index` from the frozen migration
/// `20261028000100_chat_history_session_index`), with `rows` invented rows in
/// the largest.
async fn leave_retired_tables(pool: &sqlx::AnyPool, rows: usize) {
    for statement in [
        "CREATE TABLE IF NOT EXISTS chat_blind_index (session_id TEXT NOT NULL, token_hmac BLOB NOT NULL, \
         token_kind TEXT NOT NULL, org_id TEXT NOT NULL DEFAULT '')",
        "CREATE INDEX IF NOT EXISTS idx_chat_blind_index_session ON chat_blind_index (session_id)",
        "CREATE TABLE IF NOT EXISTS chat_fts_snapshots (snapshot_id TEXT PRIMARY KEY, payload BLOB)",
        "CREATE TABLE IF NOT EXISTS history_blind_index (conversation_id TEXT NOT NULL, token_hmac BLOB NOT NULL)",
    ] {
        sqlx::query(statement).execute(pool).await.expect("create a retired table");
    }
    for n in 0..rows {
        sqlx::query(
            "INSERT INTO chat_blind_index (session_id, token_hmac, token_kind) VALUES (?, ?, 'word')",
        )
        .bind(format!("session-{}", n % 50))
        .bind(vec![(n % 251) as u8; 16])
        .execute(pool)
        .await
        .expect("insert an invented token row");
    }
}

/// SDS-AREQ14 for the retired tables: small ones are dropped; ones whose
/// pages total the threshold or more are left, and their size (at least the
/// threshold) is reported for the offline step. The measure reads no more
/// than the threshold's worth of pages.
#[tokio::test]
async fn retired_tables_are_dropped_when_small_and_reported_when_not() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");

    leave_retired_tables(db.pool(), 20).await;
    let outcome = drop_retired_blind_index_tables(db.pool(), 64 * 1024 * 1024)
        .await
        .expect("measure and drop");
    assert!(
        matches!(outcome, RetiredBlindIndexTables::Dropped(ref tables) if tables.len() == 3),
        "small tables are dropped: {outcome:?}"
    );
    assert_eq!(
        retired_tables_present(db.pool()).await,
        Vec::<String>::new()
    );

    let outcome = drop_retired_blind_index_tables(db.pool(), 64 * 1024 * 1024)
        .await
        .expect("nothing left");
    assert_eq!(outcome, RetiredBlindIndexTables::None, "nothing to drop");

    leave_retired_tables(db.pool(), 4_000).await;
    let threshold = 32 * 1024;
    let outcome = drop_retired_blind_index_tables(db.pool(), threshold).await.expect("measure");
    match outcome {
        RetiredBlindIndexTables::Kept {
            at_least_bytes,
            ref tables,
        } => {
            assert!(at_least_bytes >= threshold, "{at_least_bytes}");
            assert_eq!(tables.len(), 3, "{tables:?}");
        }
        other => panic!("large tables are kept: {other:?}"),
    }
    assert_eq!(
        retired_tables_present(db.pool()).await.len(),
        3,
        "nothing was dropped"
    );
}
