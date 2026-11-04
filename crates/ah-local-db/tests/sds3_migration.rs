// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: migration from the SDS8 row-encrypted store (in `daemon.sqlite`) to
//! the page-encrypted `history.sqlite`.
//!
//! CRITICAL SAFETY: every fixture database is built in a fresh temp dir with
//! invented data (`fixture.*@example.invalid`). No test points the migration
//! at a real user database, the real keyring, the real HOME or XDG dirs. The
//! migration is exercised only against these temp fixtures.
//!
//! No mocks: real SQLite files, real SQLCipher on the target, the real SDS8
//! store as the source.

use ah_local_db::chat_history::EncryptedChatHistoryStore;
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE,
};
use ah_local_db::history::migration::{backup_path_for, copy_conversations, migrate_history};
use ah_local_db::history::{
    EncryptedHistoryStore, Fts5HistoryStore, HistoryFilter, HistoryStore, SyncAccount, SyncPage,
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
            first_activity: Some("2026-10-25T08:00:00.000Z".to_string()),
            last_activity: Some("2026-10-25T09:00:00.000Z".to_string()),
            message_count: 2,
            url: None,
        },
        messages: vec![
            HistoryMessage {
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
            },
            HistoryMessage {
                message: InboundMessage {
                    channel_type: "slack".to_string(),
                    platform_message_id: "2.0".to_string(),
                    platform_chat_id: "C0GEN".to_string(),
                    platform_user_id: "U0BEN".to_string(),
                    author_display: Some("Fixture Ben".to_string()),
                    body: format!("reply about {title}"),
                    timestamp: 1_792_483_260,
                    thread_ref: None,
                },
                role: HistoryAuthorRole::SelfUser,
                platform_time: None,
                edited_at: None,
                reply_to: Some("1.0".to_string()),
                reactions: Vec::new(),
                attachments: Vec::new(),
                model: None,
            },
        ],
    }
}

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
    ]
}

fn messages_filter() -> HistoryFilter {
    HistoryFilter::of_sources(&[MESSAGES_SOURCE])
}

/// Build a populated legacy store at `path`, returning the store and the
/// decrypted transcripts it holds (as the store minted them).
async fn populate(path: &std::path::Path) -> (EncryptedHistoryStore, Vec<ConversationTranscript>) {
    let db = Database::open_sqlite_path(path, &PoolConfig::default())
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
            conversations: corpus(),
            position: Some("p1".to_string()),
            complete: true,
        })
        .await
        .expect("write corpus");
    let mut transcripts = Vec::new();
    for conversation in legacy.conversations(&messages_filter(), 100).await.expect("list") {
        transcripts.push(
            legacy
                .transcript(&conversation.id, &messages_filter())
                .await
                .expect("read")
                .expect("present"),
        );
    }
    (legacy, transcripts)
}

/// The required SDS3 verification test: running the migration twice over a
/// populated legacy store yields one copy of each session, with byte-identical
/// decrypted turns.
#[tokio::test]
async fn test_migration_from_row_encrypted_store_is_idempotent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");

    let (legacy, originals) = populate(&daemon).await;
    drop(legacy); // release the pool so the migration can reopen the file
    assert_eq!(originals.len(), 4, "the corpus has four conversations");

    let first = migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect("first migration");
    assert_eq!(first.copied, 4, "the first run copies every conversation");
    assert!(first.dropped, "the legacy tables are dropped after copying");
    assert!(first.backup_path.is_some(), "a backup was taken");

    let second = migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect("second migration");
    assert_eq!(
        second.copied, 0,
        "the second run copies nothing (legacy is empty)"
    );

    // Exactly one copy of each conversation, byte-identical decrypted turns.
    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        4,
        "one copy of each conversation after two runs"
    );
    for original in &originals {
        let migrated = target
            .transcript(&original.conversation.id)
            .await
            .expect("read")
            .expect("present");
        assert_eq!(
            &migrated, original,
            "the migrated transcript must be byte-identical"
        );
    }
}

/// Resumability: a migration interrupted partway (modelled by pre-copying some
/// conversations into the target) re-runs to completion and keeps exactly one
/// copy of each, and `copy_conversations` never drops the source.
#[tokio::test]
async fn interrupted_migration_resumes_and_keeps_one_copy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, originals) = populate(&daemon).await;

    // A target that already holds the first two conversations, as if a prior
    // run had been interrupted after writing them.
    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    target.upsert_transcript(&originals[0]).await.expect("pre-copy 0");
    target.upsert_transcript(&originals[1]).await.expect("pre-copy 1");
    assert_eq!(target.conversation_count().await.expect("count"), 2);

    // Resume.
    let report = copy_conversations(&legacy, &target).await.expect("resume copy");
    assert_eq!(
        report.skipped, 2,
        "the two already-copied conversations are skipped"
    );
    assert_eq!(report.copied, 2, "the remaining two are copied");
    assert!(!report.dropped, "copy_conversations never drops the source");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        4,
        "exactly one copy of each after the resume"
    );

    // The source is intact: copy_conversations did not drop it.
    assert_eq!(
        legacy.conversations(&messages_filter(), 100).await.expect("list").len(),
        4,
        "the legacy store still has every conversation"
    );

    // Running the copy a third time is a no-op (full idempotency).
    let again = copy_conversations(&legacy, &target).await.expect("third copy");
    assert_eq!(again.copied, 0);
    assert_eq!(again.skipped, 4);
    assert_eq!(target.conversation_count().await.expect("count"), 4);
}

/// The backup is created before mutating and is a valid pre-migration
/// snapshot: after the migration drops the live tables, the backup still holds
/// every conversation, readable with the original key hierarchy.
#[tokio::test]
async fn migration_keeps_a_valid_pre_migration_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);

    migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect("migrate");

    let backup = backup_path_for(&daemon);
    assert!(backup.exists(), "the backup file exists");

    // The live daemon.sqlite has had its history tables dropped...
    let live_db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open live");
    let live = EncryptedHistoryStore::new(
        EncryptedChatHistoryStore::open_with_master_key(
            live_db.pool().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open live store"),
    );
    assert!(
        live.conversations(&messages_filter(), 100).await.expect("list").is_empty(),
        "the live store's conversations were migrated out"
    );
    drop(live);

    // ...but the backup is the pristine pre-migration snapshot.
    let backup_db = Database::open_sqlite_path(&backup, &PoolConfig::default())
        .await
        .expect("open backup");
    let backup_store = EncryptedHistoryStore::new(
        EncryptedChatHistoryStore::open_with_master_key(
            backup_db.pool().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open backup store"),
    );
    let restored = backup_store.conversations(&messages_filter(), 100).await.expect("list backup");
    assert_eq!(
        restored.len(),
        originals.len(),
        "the backup still holds every conversation"
    );
}
