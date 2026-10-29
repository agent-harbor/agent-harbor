// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS4: the lockable history key, the X25519 recipient key, and the sealed
//! ingest spool, exercised against real SQLCipher/SQLite temp files.
//!
//! No mocks. `history.sqlite` is a real SQLCipher database and `daemon.sqlite`
//! a real SQLite file, both in a temporary directory. Every identity, body and
//! secret is an invented fixture (`fixture.*@example.invalid`,
//! `fixture-spool-secret-*`); no test touches a real user database, the real
//! keyring or the real HOME. The history key is a fixed test constant, never a
//! keyring-provisioned key.

use ah_local_db::chat_history_lock::{LockedHistoryState, lock_history_key, unlock};
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE,
};
use ah_local_db::history::ingest_spool;
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{Fts5HistoryStore, HistoryFilter, SyncAccount, Unfiltered};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;

/// The history master key the locked store is keyed with. A fixed test
/// constant; production loads it from the OS keystore.
const HISTORY_KEY: [u8; 32] = [0x11; 32];
const PASSPHRASE: &[u8] = b"an invented locked-history passphrase";
/// A unique, unmistakable token in the backfilled body so an at-rest scan is
/// non-vacuous.
const BODY_SECRET: &str = "fixture-spool-secret-heron-xyzzy";

fn account() -> SyncAccount {
    SyncAccount {
        platform: "slack".to_string(),
        account_id: "T0FIXTURE.U0FIXTURE".to_string(),
        label: Some("fixture.ada@example.invalid".to_string()),
    }
}

/// One invented conversation whose body carries [`BODY_SECRET`].
fn convo() -> ConversationTranscript {
    let account = account();
    ConversationTranscript {
        conversation: Conversation {
            id: "slack:C0GEN/2026-10-29".to_string(),
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            platform: "slack".to_string(),
            platform_conversation_id: Some("C0GEN/2026-10-29".to_string()),
            unit: ConversationUnit::SlidingWindow,
            title: "heron wading notes".to_string(),
            participants: vec!["Fixture Ada".to_string()],
            first_activity: Some("2026-10-29T08:00:00.000Z".to_string()),
            last_activity: Some("2026-10-29T09:00:00.000Z".to_string()),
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
                body: format!("the grey heron stalks a fish {BODY_SECRET}"),
                timestamp: 1_793_000_000,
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

fn messages_filter() -> HistoryFilter {
    HistoryFilter::of_sources(&[MESSAGES_SOURCE])
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// The SDS4 verification test: with history locked, a backfill write is
/// spooled, is unreadable without the passphrase, and appears in search after
/// unlock.
#[tokio::test]
async fn test_locked_history_spools_writes_and_applies_on_unlock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon_path = dir.path().join("daemon.sqlite");
    let history_path = dir.path().join("history.sqlite");

    // --- Lock the history key under the passphrase. ---
    let history_key = SymmetricKey::from_bytes(HISTORY_KEY);
    let locked: LockedHistoryState = lock_history_key(&history_key, PASSPHRASE).expect("lock");
    // The history key is now dropped from this scope (wiped on drop); only the
    // recipient public key is available while locked.
    drop(history_key);
    let recipient_public = locked.recipient_public();

    // --- While locked: a backfill write is sealed to the recipient and
    //     spooled in daemon.sqlite. history.sqlite is NOT opened. ---
    let daemon = Database::open_sqlite_path(&daemon_path, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let transcript = convo();
    let row_id = ingest_spool::spool_sealed_write(daemon.pool(), &recipient_public, &transcript)
        .await
        .expect("spool a sealed write");
    assert!(row_id > 0);
    assert_eq!(
        ingest_spool::pending_count(daemon.pool()).await.expect("count"),
        1,
        "one write should be queued"
    );

    // --- The spool row is ciphertext at rest: the body secret appears nowhere
    //     in the sealed blob, nor anywhere in the daemon.sqlite bytes. ---
    let blobs = ingest_spool::sealed_blobs(daemon.pool()).await.expect("blobs");
    assert_eq!(blobs.len(), 1);
    assert!(
        !contains(&blobs[0].1, BODY_SECRET.as_bytes()),
        "the sealed spool blob must not contain the plaintext body"
    );
    for suffix in ["", "-wal", "-shm"] {
        let p = dir.path().join(format!("daemon.sqlite{suffix}"));
        if let Ok(bytes) = std::fs::read(&p) {
            assert!(
                !contains(&bytes, BODY_SECRET.as_bytes()),
                "the plaintext body must not appear in daemon.sqlite{suffix}"
            );
        }
    }

    // --- The spool is unreadable without the passphrase. A wrong passphrase
    //     recovers no recipient key, so the blob cannot be opened. ---
    assert!(unlock(&locked, b"the wrong passphrase").is_err());

    // --- Unlock with the right passphrase, then drain the spool into the
    //     history store. ---
    let unlocked = unlock(&locked, PASSPHRASE).expect("unlock");
    assert_eq!(unlocked.history_key.as_bytes(), &HISTORY_KEY);

    let store = Fts5HistoryStore::open(&history_path, unlocked.history_key)
        .await
        .expect("open history.sqlite with the unlocked key");
    let applied = ingest_spool::drain_and_apply(daemon.pool(), &unlocked.recipient, &store)
        .await
        .expect("drain and apply");
    assert_eq!(applied, 1, "one spooled write should apply");
    assert_eq!(
        ingest_spool::pending_count(daemon.pool()).await.expect("count"),
        0,
        "the spool is empty after the drain"
    );

    // --- The backfilled conversation now appears in search. ---
    let query = HistoryQuery::parse("heron").expect("parse query");
    let outcome = store.search(&query, &messages_filter(), 20, &Unfiltered).await.expect("search");
    assert!(
        !outcome.hits.is_empty(),
        "the unsealed conversation must be searchable"
    );
    assert!(
        outcome.hits.iter().any(|hit| hit.conversation.title == "heron wading notes"),
        "the backfilled conversation should be a hit"
    );

    // Non-vacuous control: a term that is not in the corpus finds nothing.
    let miss = store
        .search(
            &HistoryQuery::parse("flamingo").expect("parse"),
            &messages_filter(),
            20,
            &Unfiltered,
        )
        .await
        .expect("search");
    assert!(miss.hits.is_empty(), "an absent term must not match");
}

/// A spool drain with the wrong recipient key fails closed and leaves the row
/// in place, rather than dropping queued content.
#[tokio::test]
async fn draining_with_the_wrong_recipient_fails_closed_and_keeps_the_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon_path = dir.path().join("daemon.sqlite");
    let history_path = dir.path().join("history.sqlite");

    let history_key = SymmetricKey::from_bytes(HISTORY_KEY);
    let locked = lock_history_key(&history_key, PASSPHRASE).expect("lock");
    drop(history_key);

    let daemon = Database::open_sqlite_path(&daemon_path, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    ingest_spool::spool_sealed_write(daemon.pool(), &locked.recipient_public(), &convo())
        .await
        .expect("spool");

    // A different, unrelated locked history yields a different recipient key.
    let other = lock_history_key(&SymmetricKey::from_bytes([0x22; 32]), b"other").expect("lock");
    let other_unlocked = unlock(&other, b"other").expect("unlock");
    let store = Fts5HistoryStore::open(&history_path, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open history.sqlite");

    let result =
        ingest_spool::drain_and_apply(daemon.pool(), &other_unlocked.recipient, &store).await;
    assert!(
        result.is_err(),
        "the wrong recipient cannot unseal the spool"
    );
    assert_eq!(
        ingest_spool::pending_count(daemon.pool()).await.expect("count"),
        1,
        "a row that cannot be unsealed must stay in the spool"
    );
}
