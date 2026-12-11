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
use ah_local_db::history::migration::{
    CopyPacing, backup_files_for, backup_path_for, copy_conversations, copy_conversations_paced,
    migrate_history, remove_pre_migration_backup, verify_copy,
};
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
    assert!(
        first.backup_removed,
        "the verified migration removed its backup"
    );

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

/// The backup files of `daemon` that exist: its `*.pre-sds3.bak` and the
/// SQLite sidecars beside it. The backup of a plaintext `daemon.sqlite` is a
/// complete plaintext copy of the database.
fn leftover_backup_files(daemon: &std::path::Path) -> Vec<std::path::PathBuf> {
    let backup = backup_path_for(daemon);
    ["", "-wal", "-shm", "-journal"]
        .iter()
        .map(|suffix| {
            let mut name = backup.as_os_str().to_os_string();
            name.push(suffix);
            std::path::PathBuf::from(name)
        })
        .filter(|path| path.exists())
        .collect()
}

/// Security: the `*.pre-sds3.bak` backup (and its `-wal`) is a complete copy
/// of `daemon.sqlite`, plaintext while the database is, and nothing removed
/// it: it outlived the migration and `ah server encrypt-database`. Once the
/// migration has verified that `history.sqlite` holds every record it copied,
/// the backup and its sidecars are removed.
#[tokio::test]
async fn a_verified_migration_leaves_no_plaintext_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);

    let report = migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect("migrate");
    assert_eq!(report.copied, originals.len() as u64, "{report:?}");
    assert!(report.dropped, "{report:?}");
    assert_eq!(
        report.backup_path.as_deref(),
        Some(backup_path_for(&daemon).as_path()),
        "the migration took its backup before mutating"
    );
    assert_eq!(
        leftover_backup_files(&daemon),
        Vec::<std::path::PathBuf>::new(),
        "a verified migration leaves no plaintext backup of daemon.sqlite behind"
    );
    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        originals.len() as u64,
        "the history the backup held is in history.sqlite"
    );
}

/// Security, the path a server takes: the first history open copies the
/// legacy history while the daemon's own connections hold `daemon.sqlite`
/// open (so its `-wal` exists and is backed up too). Once the copy is
/// verified, no backup file remains; `daemon.sqlite` itself is untouched.
#[tokio::test]
async fn open_removes_the_plaintext_backup_once_its_copy_verifies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let marker = dir.path().join("history.sqlite.sds3-migrated");
    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);

    let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    let backend = ah_local_db::history::open_history_backend(sync)
        .await
        .expect("first open migrates");
    drop(backend);

    assert!(marker.exists(), "the completed copy is recorded");
    let legacy_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM history_conversations")
        .fetch_one(db.pool())
        .await
        .expect("the legacy table is still there");
    assert_eq!(
        legacy_rows,
        originals.len() as i64,
        "removing the backup leaves daemon.sqlite's rows untouched"
    );
    assert_eq!(
        leftover_backup_files(&daemon),
        Vec::<std::path::PathBuf>::new(),
        "a verified copy leaves no plaintext backup of daemon.sqlite behind"
    );
}

/// The control of the two tests above: the backup is the recovery copy.
/// Taken before anything is mutated, it is a valid pre-migration snapshot,
/// and a migration that fails (here the target refuses the copy, because it
/// already mints adapter ids with another key) keeps it: it still holds every
/// conversation, readable with the original key hierarchy.
#[tokio::test]
async fn a_failed_migration_keeps_a_valid_pre_migration_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);
    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    let account = account();
    target
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            account: Some(account),
            conversations: vec![numbered(1)],
            position: None,
            complete: false,
        })
        .await
        .expect("a sync before the migration");
    drop(target);

    let error = migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect_err("the target refuses the copy");
    assert!(error.to_string().contains("another key"), "{error}");

    let backup = backup_path_for(&daemon);
    assert!(backup.exists(), "a failed migration keeps its backup");

    // The live daemon.sqlite was not mutated: the copy failed before the drop.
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
    assert_eq!(
        live.conversations(&messages_filter(), 100).await.expect("list").len(),
        originals.len(),
        "nothing was dropped"
    );
    drop(live);

    // The backup is the pristine pre-migration snapshot.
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

/// A small invented Slack conversation numbered `n`, distinct in id, title and
/// activity, for the bulk corpus.
fn numbered(n: usize) -> ConversationTranscript {
    let mut transcript = convo(
        &format!("bulk-{n:05}"),
        &format!("bulk day {n}"),
        &format!("bulk body {n}"),
    );
    // Distinct activity, so the listing order is total.
    let minute = n % 60;
    let hour = (n / 60) % 24;
    let day = 1 + n / (60 * 24);
    transcript.conversation.last_activity =
        Some(format!("2026-09-{day:02}T{hour:02}:{minute:02}:00.000Z"));
    transcript.conversation.first_activity = transcript.conversation.last_activity.clone();
    transcript.messages.truncate(1);
    transcript.conversation.message_count = 1;
    transcript
}

/// SDS3 Outstanding Task: a store larger than the `MAX_SCAN` cap of a listing
/// migrates whole. The SDS8 listing stops at the cap, which is what the first
/// version of the copy read; the copy now pages through every id.
#[tokio::test]
async fn migration_copies_a_store_larger_than_the_listing_cap() {
    const TOTAL: usize = ah_local_db::history::MAX_SCAN + 50;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");

    let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let legacy = EncryptedHistoryStore::new(
        EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open chat store"),
    );
    let all: Vec<ConversationTranscript> = (0..TOTAL).map(numbered).collect();
    for (index, page) in all.chunks(250).enumerate() {
        let account = account();
        legacy
            .write_sync_page(SyncPage {
                source: MESSAGES_SOURCE.to_string(),
                partition: Some(account.partition()),
                account: Some(account),
                conversations: page.to_vec(),
                position: Some(format!("page-{index}")),
                complete: false,
            })
            .await
            .expect("write a bulk page");
    }
    assert_eq!(
        legacy.conversations(&messages_filter(), usize::MAX).await.expect("list").len(),
        ah_local_db::history::MAX_SCAN,
        "the SDS8 listing stops at the cap, so a copy that read it would lose the rest"
    );

    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    let report = copy_conversations(&legacy, &target).await.expect("copy");
    assert_eq!(report.copied, TOTAL as u64, "every conversation is copied");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        TOTAL as u64
    );
    // The oldest conversations, which a capped listing never reaches, arrived
    // byte-identical.
    let ids = legacy.conversation_ids(&messages_filter()).await.expect("ids");
    assert_eq!(ids.len(), TOTAL);
    for id in ids.iter().rev().take(60) {
        let original =
            legacy.transcript(id, &messages_filter()).await.expect("read").expect("present");
        let copied = target.transcript(id).await.expect("read").expect("copied");
        assert_eq!(
            copied, original,
            "conversation {id} is copied byte-identical"
        );
    }

    let again = copy_conversations(&legacy, &target).await.expect("second copy");
    assert_eq!(
        (again.copied, again.skipped),
        (0, TOTAL as u64),
        "a second copy is a no-op"
    );
}

/// The cursors move with the conversations: an adapter account's cursor,
/// whose partition the SDS8 store keys by a keyed tag, arrives under its
/// partition with its position; a migrated conversation keeps its id, so a
/// later sync of it in the new store merges into it instead of adding a
/// second copy; and a cursor of an account with no conversation, whose
/// partition cannot be recovered from its tag, is reported as dropped.
#[tokio::test]
async fn migration_carries_the_cursors_and_the_adapter_ids() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    let empty_account = SyncAccount {
        platform: "slack".to_string(),
        account_id: "T0EMPTY.U0EMPTY".to_string(),
        label: None,
    };
    legacy
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(empty_account.partition()),
            account: Some(empty_account.clone()),
            conversations: Vec::new(),
            position: Some("empty-p1".to_string()),
            complete: false,
        })
        .await
        .expect("write an empty page");

    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    let report = copy_conversations(&legacy, &target).await.expect("copy");
    assert_eq!(report.copied, 4);
    assert_eq!(report.cursors_copied, 1, "the account's cursor is copied");
    assert_eq!(
        report.cursors_dropped, 1,
        "the empty account's cursor cannot be named"
    );

    let partition = account().partition();
    let cursor = target
        .sync_cursor(MESSAGES_SOURCE, Some(&partition))
        .await
        .expect("cursor")
        .expect("migrated");
    let original = legacy
        .sync_cursor(MESSAGES_SOURCE, Some(&partition))
        .await
        .expect("cursor")
        .expect("present");
    assert_eq!(
        cursor, original,
        "the cursor arrives whole, position included"
    );
    assert_eq!(cursor.position.as_deref(), Some("p1"));

    // A later sync of a migrated conversation merges into it.
    let mut again = corpus().remove(0);
    again.messages[1].message.body = "an edited reply about herons".to_string();
    target
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(partition.clone()),
            account: Some(account()),
            conversations: vec![again],
            position: Some("p2".to_string()),
            complete: true,
        })
        .await
        .expect("sync after the migration");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        4,
        "the synced conversation merged into its migrated copy"
    );
    let heron = originals
        .iter()
        .find(|t| t.conversation.title == "heron wading notes")
        .expect("heron");
    let merged = target.transcript(&heron.conversation.id).await.expect("read").expect("present");
    assert_eq!(
        merged.messages[1].message.body,
        "an edited reply about herons"
    );
    let advanced = target
        .sync_cursor(MESSAGES_SOURCE, Some(&partition))
        .await
        .expect("cursor")
        .expect("present");
    assert_eq!(advanced.position.as_deref(), Some("p2"));
    assert_eq!(
        advanced.synced_conversations,
        original.synced_conversations + 1
    );

    // A second copy keeps the cursor the new store advanced.
    let second = copy_conversations(&legacy, &target).await.expect("second copy");
    assert_eq!(second.cursors_copied, 0);
    let kept = target
        .sync_cursor(MESSAGES_SOURCE, Some(&partition))
        .await
        .expect("cursor")
        .expect("present");
    assert_eq!(
        kept.position.as_deref(),
        Some("p2"),
        "the newer cursor wins"
    );
}

/// A target that already mints adapter ids with another key, and holds
/// adapter conversations, refuses to take over the legacy store's
/// conversations, because their ids would no longer match a later sync.
#[tokio::test]
async fn a_target_minting_with_another_key_refuses_the_migration() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, _) = populate(&daemon).await;
    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    let account = account();
    target
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            account: Some(account),
            conversations: vec![numbered(1)],
            position: None,
            complete: false,
        })
        .await
        .expect("a sync before the migration");
    let error = copy_conversations(&legacy, &target).await.expect_err("refused");
    assert!(error.to_string().contains("another key"), "{error}");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        1,
        "nothing copied"
    );
}

/// Hot fix (SDS3 online end step): the first open copies the legacy history
/// into `history.sqlite` but must NOT drop the legacy tables or `VACUUM`
/// `daemon.sqlite` (on a 44 GB database the DROP held the write lock for over
/// an hour and every write failed). It records the completed copy in a marker
/// so the next open does not copy again.
#[tokio::test]
async fn open_migrates_without_dropping_legacy_tables_and_records_a_marker() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = ah_local_db::history::history_database_path_beside(&daemon);
    let marker = dir.path().join("history.sqlite.sds3-migrated");

    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);

    let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    let backend = ah_local_db::history::open_history_backend(sync)
        .await
        .expect("first open migrates");
    drop(backend);

    // The legacy tables are still there, with their rows.
    let legacy_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM history_conversations")
        .fetch_one(db.pool())
        .await
        .expect("history_conversations must still exist: the open must not DROP it");
    assert_eq!(
        legacy_rows,
        originals.len() as i64,
        "the legacy rows are untouched"
    );
    assert!(
        marker.exists(),
        "the completed copy is recorded in a marker"
    );

    // The copy happened.
    let target = Fts5HistoryStore::open(
        &history,
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open target");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        originals.len() as u64
    );
    drop(target);

    // With the marker, the legacy tables no longer trigger a migration: a
    // second open (a new process, modelled by a fresh store) takes no
    // migration lock and copies nothing.
    let lock = dir.path().join("history.sqlite.migrate.lock");
    std::fs::remove_file(&lock).ok();
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("reopen chat store");
    ah_local_db::history::open_history_backend(sync).await.expect("second open");
    assert!(
        !lock.exists(),
        "a recorded migration is not run (or locked) again"
    );
}

/// SDS3 specifies a WAL `history.sqlite` (every page encrypted, "including the
/// WAL"). The store was left in SQLite's rollback journal, where a write
/// transaction blocks the readers, so the migration, which writes one record
/// after another, starved every history read.
#[tokio::test]
async fn history_sqlite_opens_in_wal_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let history = dir.path().join("history.sqlite");
    let store = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open");
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(store.pool())
        .await
        .expect("journal mode");
    assert!(mode.eq_ignore_ascii_case("wal"), "journal mode is {mode}");
    drop(store);
    // WAL is kept in the file: a second open reads it back.
    let again = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("reopen");
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(again.pool())
        .await
        .expect("journal mode");
    assert!(
        mode.eq_ignore_ascii_case("wal"),
        "journal mode after reopen is {mode}"
    );
}

/// The background copy leaves the write lock free between records: it pauses
/// after each copied record for at least the pacing's gap, so a writer that
/// waits for the lock (a reimport, a finalize) gets it instead of waiting for
/// the whole copy.
#[tokio::test]
async fn a_paced_copy_pauses_between_records_and_still_copies_them_all() {
    let pacing = CopyPacing {
        min_gap: std::time::Duration::from_millis(60),
        idle_ratio: 0.0,
        max_gap: std::time::Duration::from_millis(60),
    };
    // The gap: the longer of the minimum and the work times the ratio, capped.
    assert_eq!(
        CopyPacing::NONE.gap_after(std::time::Duration::from_secs(5)),
        std::time::Duration::ZERO
    );
    assert_eq!(
        CopyPacing::BACKGROUND.gap_after(std::time::Duration::ZERO),
        CopyPacing::BACKGROUND.min_gap
    );
    assert_eq!(
        CopyPacing::BACKGROUND.gap_after(std::time::Duration::from_secs(3)),
        std::time::Duration::from_millis(750)
    );
    assert_eq!(
        CopyPacing::BACKGROUND.gap_after(std::time::Duration::from_secs(300)),
        CopyPacing::BACKGROUND.max_gap
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    let target = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        SymmetricKey::from_bytes(HISTORY_KEY),
    )
    .await
    .expect("open target");

    let started = std::time::Instant::now();
    let report = copy_conversations_paced(&legacy, &target, pacing).await.expect("paced copy");
    let took = started.elapsed();
    assert_eq!(
        report.copied,
        originals.len() as u64,
        "every conversation is copied"
    );
    assert!(
        took >= pacing.min_gap * u32::try_from(originals.len()).expect("count"),
        "{} copies took {took:?}: no pause after each",
        originals.len()
    );
}

/// A marker whose `history.sqlite` was deleted (to migrate again) must not
/// vouch for the empty file the next open creates: the open takes the marker
/// away and copies again.
#[tokio::test]
async fn a_stale_marker_without_its_history_file_migrates_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = ah_local_db::history::history_database_path_beside(&daemon);
    let marker = dir.path().join("history.sqlite.sds3-migrated");
    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);

    let open = || async {
        let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        let sync = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open chat store");
        let backend = ah_local_db::history::open_history_backend(sync)
            .await
            .expect("open the history");
        drop(backend);
        db.pool().close().await;
    };
    open().await;
    assert!(marker.exists(), "the first open records the copy");
    assert!(ah_local_db::history::migration_recorded_beside(&daemon));

    // The operator deletes history.sqlite to migrate again; the marker stays.
    for suffix in ["", "-wal", "-shm"] {
        std::fs::remove_file(format!("{}{suffix}", history.display())).ok();
    }
    assert!(marker.exists());
    assert!(
        !ah_local_db::history::migration_recorded_beside(&daemon),
        "no file: not recorded"
    );
    open().await;

    let target = Fts5HistoryStore::open(
        &history,
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open target");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        originals.len() as u64,
        "the history was copied again, not served empty"
    );
}

/// The control of [`open_removes_the_plaintext_backup_once_its_copy_verifies`]:
/// a first open whose copy fails (`history.sqlite` already mints adapter ids
/// with another key) records no completed copy and keeps the backup, the
/// recovery copy of the history it did not take over.
#[tokio::test]
async fn an_open_whose_copy_fails_keeps_the_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = ah_local_db::history::history_database_path_beside(&daemon);
    let marker = dir.path().join("history.sqlite.sds3-migrated");
    let (legacy, _) = populate(&daemon).await;
    drop(legacy);
    let target = Fts5HistoryStore::open(
        &history,
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open target");
    let account = account();
    target
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            account: Some(account),
            conversations: vec![numbered(1)],
            position: None,
            complete: false,
        })
        .await
        .expect("a sync before the migration");
    drop(target);

    let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    let error = ah_local_db::history::open_history_backend(sync)
        .await
        .expect_err("the copy is refused");
    assert!(error.to_string().contains("another key"), "{error}");
    assert!(!marker.exists(), "no completed copy is recorded");
    assert!(
        backup_path_for(&daemon).exists(),
        "a failed copy keeps the backup"
    );
}

/// [`remove_pre_migration_backup`] removes the backup and each of its SQLite
/// sidecars, and returns them; the database and its own sidecars, and any
/// other file beside them, stay (the control). A second call finds nothing to
/// remove and is not an error.
#[test]
fn removing_the_backup_removes_its_sidecars_and_nothing_else() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let backups = backup_files_for(&daemon);
    assert_eq!(
        backups
            .iter()
            .map(|path| path.file_name().expect("name").to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        [
            "daemon.sqlite.pre-sds3.bak",
            "daemon.sqlite.pre-sds3.bak-wal",
            "daemon.sqlite.pre-sds3.bak-shm",
            "daemon.sqlite.pre-sds3.bak-journal",
        ]
    );
    let kept: Vec<std::path::PathBuf> = ["daemon.sqlite", "daemon.sqlite-wal", "notes.txt"]
        .iter()
        .map(|name| dir.path().join(name))
        .collect();
    for file in backups.iter().chain(&kept) {
        std::fs::write(file, b"fixture").expect("write a fixture file");
    }

    let removed = remove_pre_migration_backup(&daemon).expect("remove");
    assert_eq!(
        removed, backups,
        "every backup file is removed and reported"
    );
    assert_eq!(
        leftover_backup_files(&daemon),
        Vec::<std::path::PathBuf>::new()
    );
    for file in &kept {
        assert!(
            file.exists(),
            "{} is not a backup and stays",
            file.display()
        );
    }
    assert_eq!(
        remove_pre_migration_backup(&daemon).expect("remove again"),
        Vec::<std::path::PathBuf>::new(),
        "nothing left to remove"
    );
}

/// [`verify_copy`] counts the legacy records the target lacks, so an
/// incomplete copy keeps the backup, and finds a completed copy complete.
#[tokio::test]
async fn verify_copy_counts_what_the_target_lacks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    let target = Fts5HistoryStore::open(&history, SymmetricKey::from_bytes(HISTORY_KEY))
        .await
        .expect("open target");
    target.upsert_transcript(&originals[0]).await.expect("pre-copy 0");

    let partial = verify_copy(&legacy, &target).await.expect("verify");
    assert_eq!(partial.conversations_missing, 3, "{partial:?}");
    assert!(!partial.is_complete());

    copy_conversations(&legacy, &target).await.expect("copy");
    let complete = verify_copy(&legacy, &target).await.expect("verify again");
    assert_eq!(complete, Default::default(), "{complete:?}");
    assert!(complete.is_complete());
}
