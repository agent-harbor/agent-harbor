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

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSurface, ChatTurn,
    EncryptedChatHistoryStore, UpsertChatSessionRequest,
};
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE,
};
use ah_local_db::history::migration::{
    CopyPacing, backup_files_for, backup_path_for, copy_conversations, copy_conversations_paced,
    migrate_history, remove_pre_migration_backup, verify_copy,
};
use ah_local_db::history::{
    DeletionCheck, EncryptedHistoryStore, Fts5HistoryStore, HistoryFilter, HistoryOpenOptions,
    HistoryStore, SessionIndexStore as _, SkippedRecords, SyncAccount, SyncPage, TakeoverOptions,
    legacy_tables_refilled_beside,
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

// ---------------------------------------------------------------------------
// #71: the plaintext pre-SDS3 backup on hosts that are already migrated, the
// marker of a copy that does not verify, and the steps it stops.
// ---------------------------------------------------------------------------

/// The marker the SDS3 migration writes beside `history.sqlite`.
fn marker_beside(daemon: &std::path::Path) -> std::path::PathBuf {
    let mut name = ah_local_db::history::history_database_path_beside(daemon).into_os_string();
    name.push(".sds3-migrated");
    std::path::PathBuf::from(name)
}

/// The permission bits of `path`.
#[cfg(unix)]
fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// Make `files` readable by every user, as an older build (and a default
/// umask) left them.
fn make_world_readable(files: &[std::path::PathBuf]) {
    #[cfg(unix)]
    for file in files {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644))
            .expect("make the file world-readable");
    }
    #[cfg(not(unix))]
    let _ = files;
}

/// The history open a server makes, which takes over the copy an older build
/// recorded ([`TakeoverOptions`]), knowing of no deletion beyond
/// `daemon.sqlite`'s (a server without a recordings directory).
fn the_servers_open() -> HistoryOpenOptions {
    HistoryOpenOptions {
        take_over: Some(TakeoverOptions::default()),
        ..HistoryOpenOptions::default()
    }
}

/// [`the_servers_open`] for a server that also knows of the deletions
/// `deleted_elsewhere` records (its recording markers), and that passes over
/// a record that cannot be read when `skip_unreadable_records`.
fn the_servers_open_with(
    deleted_elsewhere: Option<DeletionCheck>,
    skip_unreadable_records: bool,
) -> HistoryOpenOptions {
    HistoryOpenOptions {
        take_over: Some(TakeoverOptions {
            deleted_elsewhere,
            skip_unreadable_records,
        }),
        ..HistoryOpenOptions::default()
    }
}

/// One start of the new build: the daemon opens `daemon.sqlite` and the first
/// history open is the server's ([`the_servers_open`]); then every connection
/// closes.
async fn start_the_new_build(daemon: &std::path::Path) {
    start_the_new_build_with(daemon, the_servers_open()).await;
}

/// [`start_the_new_build`], with the first history open made with `options`
/// ([`ah_local_db::history::open_history_backend_with_options`]).
async fn start_the_new_build_with(daemon: &std::path::Path, options: HistoryOpenOptions) {
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    let backend = ah_local_db::history::open_history_backend_with_options(sync, options)
        .await
        .expect("open the history");
    drop(backend);
    db.close().await;
}

/// A recordings directory under `root` in which the REST server's deletion of
/// each session in `deleted` left its marker (`<recordings>/<id>/deleted.json`),
/// and the check of those markers a server passes to the history open, as
/// `recording_marked_deleted` in `ah-rest-server`'s `session_deletion` checks
/// them (a regular file, not one reached through a symbolic link).
fn recordings_marking_deleted(root: &std::path::Path, deleted: &[&str]) -> DeletionCheck {
    let recordings = root.join("recordings");
    for id in deleted {
        let directory = recordings.join(id);
        std::fs::create_dir_all(&directory).expect("the session's recording directory");
        std::fs::write(directory.join("deleted.json"), b"{}").expect("the deletion's marker");
    }
    std::sync::Arc::new(move |id: &str| {
        std::fs::symlink_metadata(recordings.join(id).join("deleted.json"))
            .is_ok_and(|metadata| metadata.is_file())
    })
}

/// Damage, in the pre-migration backup of `daemon`, the adapter conversation
/// first by id (the one [`left_by_an_older_build`] with `lost` removed from
/// `daemon.sqlite`, so only the backup holds it), so that it no longer
/// decrypts. Returns its id.
async fn damage_the_backup_only_conversation(daemon: &std::path::Path) -> String {
    use sqlx::{ConnectOptions as _, Connection as _};
    let mut backup = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(backup_path_for(daemon))
        .connect()
        .await
        .expect("open the backup");
    let id: String = sqlx::query_scalar(
        "SELECT conversation_id FROM history_conversations ORDER BY conversation_id LIMIT 1",
    )
    .fetch_one(&mut backup)
    .await
    .expect("the record only the backup holds");
    let damaged = sqlx::query(
        "UPDATE history_conversations SET encrypted_payload = zeroblob(64) \
         WHERE conversation_id = ?",
    )
    .bind(&id)
    .execute(&mut backup)
    .await
    .expect("damage the record");
    assert_eq!(damaged.rows_affected(), 1);
    backup.close().await.expect("close the backup");
    id
}

/// Delete `count` adapter conversations from the legacy table of `daemon`,
/// the first by id, so a copy made afterwards does not take them over.
async fn remove_legacy_conversations(daemon: &std::path::Path, count: usize) {
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    sqlx::query(
        "DELETE FROM history_conversations WHERE conversation_id IN \
         (SELECT conversation_id FROM history_conversations ORDER BY conversation_id LIMIT ?)",
    )
    .bind(i64::try_from(count).expect("a small count"))
    .execute(db.pool())
    .await
    .expect("remove legacy conversations");
    db.close().await;
}

/// What an older build left on a host it migrated: its pre-migration backup
/// of `daemon` (world-readable, as a default umask leaves it), its copy of
/// the history in `history.sqlite`, and the marker it wrote without checking
/// that copy. `lost` legacy conversations leave `daemon.sqlite` after the
/// backup and before the copy, so the backup holds them and `history.sqlite`
/// does not. With `dropped`, the legacy tables are dropped afterwards, as
/// `ah server maintenance drop-legacy-history` allowed on that marker: the
/// backup is then the only other copy of what the older build copied.
async fn left_by_an_older_build(
    daemon: &std::path::Path,
    lost: usize,
    dropped: bool,
) -> Vec<ConversationTranscript> {
    let (legacy, originals) = populate(daemon).await;
    ah_local_db::history::migration::backup_before_migration(daemon)
        .expect("the older build's backup");
    make_world_readable(&leftover_backup_files(daemon));
    if lost > 0 {
        remove_legacy_conversations(daemon, lost).await;
    }
    let target = Fts5HistoryStore::open(
        &ah_local_db::history::history_database_path_beside(daemon),
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open target");
    copy_conversations(&legacy, &target).await.expect("the older build's copy");
    drop(target);
    std::fs::write(marker_beside(daemon), b"sds3 copy complete\n")
        .expect("the older build's marker");
    drop(legacy);
    if dropped {
        let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        ah_local_db::history::migration::drop_legacy_history_tables_only(db.pool())
            .await
            .expect("drop the legacy tables");
        db.close().await;
    }
    originals
}

/// The key [`encrypt_database`] converts `daemon.sqlite` under.
const CONVERSION_KEY: [u8; 32] = [0x6b; 32];

/// Run `ah server encrypt-database`'s conversion of `daemon` with a valid key
/// escrow and a new backup path, both in `outside` (a directory outside the
/// database's). Returns the refusal's message, if any.
async fn encrypt_database(
    daemon: &std::path::Path,
    outside: &std::path::Path,
) -> Result<(), String> {
    use ah_local_db::daemon_db_conversion::{
        ConversionProgress, ConversionRequest, KeyEscrow, convert_database,
    };
    let key_bytes = CONVERSION_KEY;
    let escrow = outside.join("daemon-db.key.escrow");
    std::fs::write(&escrow, key_bytes).expect("write the escrow");
    let backup = outside.join("daemon.sqlite.pre-encrypt");
    let key = SymmetricKey::from_bytes(key_bytes);
    let sink = |_: &ConversionProgress| {};
    convert_database(&ConversionRequest {
        database: daemon,
        backup: &backup,
        key_escrow: KeyEscrow::File(&escrow),
        key: &key,
        progress: &sink,
        progress_interval: std::time::Duration::from_millis(5),
    })
    .await
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// #71: every file of the pre-migration backup of the daemon database is on
/// the hide list every sandbox applies, by its exact name, so the names the
/// migration writes and the names the sandboxes hide cannot drift apart.
#[test]
fn every_pre_migration_backup_file_is_on_the_sandbox_hide_list() {
    use ah_domain_types::agent_harbor_state::{
        DAEMON_DATABASE_FILE_NAME, SENSITIVE_STATE_FILE_NAMES,
    };
    let daemon = std::path::Path::new("/state/agent-harbor").join(DAEMON_DATABASE_FILE_NAME);
    let files = backup_files_for(&daemon);
    assert_eq!(
        files.len(),
        4,
        "the backup and its three sidecars: {files:?}"
    );
    for file in files {
        let name = file.file_name().and_then(|name| name.to_str()).expect("a file name");
        assert!(
            SENSITIVE_STATE_FILE_NAMES.contains(&name),
            "{name} is not on the sandbox hide list: {SENSITIVE_STATE_FILE_NAMES:?}"
        );
    }
}

/// #71: the pre-migration backup is written readable by its owner only, the
/// copied `-wal` included, even when `daemon.sqlite` itself is readable by
/// every user.
#[cfg(unix)]
#[tokio::test]
async fn the_pre_migration_backup_is_written_owner_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    // The store stays open, so `daemon.sqlite-wal` exists and is copied.
    let (legacy, _) = populate(&daemon).await;
    let mut wal = daemon.clone().into_os_string();
    wal.push("-wal");
    let wal = std::path::PathBuf::from(wal);
    assert!(wal.exists(), "the open store keeps a -wal");
    make_world_readable(&[daemon.clone(), wal]);

    ah_local_db::history::migration::backup_before_migration(&daemon).expect("backup");
    let written = leftover_backup_files(&daemon);
    assert_eq!(written.len(), 2, "the backup and its -wal: {written:?}");
    for file in &written {
        assert_eq!(
            mode_of(file),
            0o600,
            "{} is a copy of the database and must be its owner's alone",
            file.display()
        );
    }
    drop(legacy);
}

/// #71, existing installs: a host an older build migrated keeps that build's
/// plaintext backup, and its marker vouches for a copy nothing checked. The
/// new build's next start takes the copy over and checks it against both
/// `daemon.sqlite` and the backup itself and, once `history.sqlite` holds
/// every record of both, removes the backup and records the copy as
/// verified. It does so whether the legacy tables are still there or were
/// dropped (the hub's case, where the backup is the only other copy), and
/// whether the open takes the copy over (the server's) or can only check it
/// (an open without the server's deletions, which a complete copy needs no
/// takeover for).
#[tokio::test]
async fn a_host_an_older_build_migrated_loses_its_plaintext_backup_at_the_next_start() {
    for (dropped, servers) in [(false, true), (true, true), (false, false), (true, false)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon = dir.path().join("daemon.sqlite");
        let originals = left_by_an_older_build(&daemon, 0, dropped).await;
        assert_eq!(
            leftover_backup_files(&daemon).len(),
            2,
            "dropped={dropped}: the older build left its backup and its -wal"
        );
        assert!(
            !ah_local_db::history::migration_recorded_beside(&daemon),
            "dropped={dropped}: an older build's marker vouches for a copy nothing checked"
        );

        let open = if servers {
            the_servers_open()
        } else {
            HistoryOpenOptions::default()
        };
        start_the_new_build_with(&daemon, open).await;
        assert!(
            !legacy_tables_refilled_beside(&daemon),
            "dropped={dropped} servers={servers}: nothing was written back into daemon.sqlite"
        );

        assert_eq!(
            leftover_backup_files(&daemon),
            Vec::<std::path::PathBuf>::new(),
            "dropped={dropped}: the plaintext backup outlived the new build's start"
        );
        let marker = std::fs::read_to_string(marker_beside(&daemon)).expect("the marker");
        assert!(
            marker.starts_with("sds3 copy verified"),
            "dropped={dropped}: the checked copy is recorded as verified: {marker:?}"
        );
        assert!(ah_local_db::history::migration_recorded_beside(&daemon));
        let target = Fts5HistoryStore::open(
            &ah_local_db::history::history_database_path_beside(&daemon),
            ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
        )
        .await
        .expect("open target");
        assert_eq!(
            target.conversation_count().await.expect("count"),
            originals.len() as u64,
            "dropped={dropped}: the history is in history.sqlite"
        );
    }
}

/// The control of the test above: when the backup holds a record that
/// `history.sqlite` lacks and that cannot be copied (here the older build's
/// copy missed one, its legacy tables were dropped since, so the backup is
/// the record's only copy, and the record does not decrypt), the new build's
/// start tightens the backup to its owner and keeps it, keeps the older
/// build's marker (the next start tries again), and the steps that would
/// lose the record refuse: `drop-legacy-history` (which requires a verified
/// copy) and `encrypt-database` (which would remove the backup).
#[tokio::test]
async fn a_backup_holding_a_record_that_cannot_be_copied_is_kept_owner_only_and_stops_the_later_steps()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("a directory outside the database's");
    let daemon = dir.path().join("daemon.sqlite");
    left_by_an_older_build(&daemon, 1, true).await;
    // The record only the backup holds no longer decrypts.
    damage_the_backup_only_conversation(&daemon).await;

    start_the_new_build(&daemon).await;

    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("the marker"),
        "sds3 copy complete\n",
        "a copy that cannot take a record of the backup over is not verified, and the older \
         build's marker stays for the next start"
    );
    let kept = leftover_backup_files(&daemon);
    assert!(
        kept.contains(&backup_path_for(&daemon)),
        "the backup holds a record nothing else does: it is kept ({kept:?})"
    );
    #[cfg(unix)]
    for file in &kept {
        assert_eq!(mode_of(file), 0o600, "{} is tightened", file.display());
    }
    assert!(
        !ah_local_db::history::migration_recorded_beside(&daemon),
        "drop-legacy-history refuses a copy nothing verified"
    );
    let refused = encrypt_database(&daemon, outside.path()).await;
    assert!(
        refused.as_ref().is_err_and(|message| message.contains("not verified")),
        "encrypt-database refuses while the copy is not verified: {refused:?}"
    );
    assert!(
        ah_local_db::sqlite_file_is_plaintext(&daemon).expect("header"),
        "the refused conversion changed nothing"
    );
    assert!(backup_path_for(&daemon).exists(), "and removed nothing");
}

/// #71, fleet-review-1's Low of 2026-12-11, the operator's way out of the
/// control above, where a record no key opens keeps the takeover failing at
/// every start. When the server's open is told to pass such records over
/// ([`TakeoverOptions::skip_unreadable_records`]), the takeover copies
/// everything else, lists the record in the skip report beside
/// `history.sqlite` (owner-only), and the check does not count it: the copy
/// is verified and the plaintext backup removed, the record lost with it.
#[tokio::test]
async fn an_unreadable_record_is_passed_over_and_reported_when_the_operator_asks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let originals = left_by_an_older_build(&daemon, 1, true).await;
    let damaged = damage_the_backup_only_conversation(&daemon).await;

    start_the_new_build_with(&daemon, the_servers_open_with(None, true)).await;

    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the record passed over does not count, so the copy verifies"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "the plaintext backup is removed: {:?}",
        leftover_backup_files(&daemon)
    );
    assert_eq!(
        open_history_beside(&daemon).await.conversation_count().await.expect("count"),
        originals.len() as u64 - 1,
        "every other record is copied"
    );
    let history = ah_local_db::history::history_database_path_beside(&daemon);
    let report = ah_local_db::history::migration::skipped_records_path(&history);
    assert_eq!(
        std::fs::read_to_string(&report).expect("the skip report"),
        format!("conversation {damaged}\n"),
        "the report names the record passed over"
    );
    assert_eq!(
        SkippedRecords::read_beside(&history).expect("read the report").conversations,
        std::collections::BTreeSet::from([damaged]),
    );
    #[cfg(unix)]
    assert_eq!(mode_of(&report), 0o600, "the report is its owner's alone");
}

/// #71, the end-to-end path of a copy that finishes but checks incomplete,
/// on the new build's own first open. The backup is an earlier attempt's (a
/// resumed migration keeps its first, pristine snapshot), taken before one
/// record left `daemon.sqlite`; the copy takes over every record the legacy
/// store still lists and finishes, and the check finds the record the backup
/// holds missing from `history.sqlite`. The marker records the copy as
/// unverified, the backup stays, and `drop-legacy-history` and
/// `encrypt-database` refuse.
///
/// The record was removed on purpose, so the operator deletes the backup,
/// accepting its loss. The check runs once per process start: another open in the same
/// process changes nothing, and the next start checks again, finds the copy
/// complete and records it verified.
#[tokio::test]
async fn a_copy_that_finishes_but_checks_incomplete_is_recorded_unverified_and_stops_the_later_steps()
 {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("a directory outside the database's");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    ah_local_db::history::migration::backup_before_migration(&daemon)
        .expect("an earlier attempt's backup");
    drop(legacy);
    remove_legacy_conversations(&daemon, 1).await;

    start_the_new_build(&daemon).await;

    let target = Fts5HistoryStore::open(
        &ah_local_db::history::history_database_path_beside(&daemon),
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open target");
    assert_eq!(
        target.conversation_count().await.expect("count"),
        originals.len() as u64 - 1,
        "the copy finished: it took over every record the legacy store lists"
    );
    drop(target);
    let marker = std::fs::read_to_string(marker_beside(&daemon)).expect("a marker");
    assert!(
        marker.starts_with("sds3 copy unverified"),
        "a copy that checks incomplete is recorded as unverified: {marker:?}"
    );
    assert!(backup_path_for(&daemon).exists(), "its backup is kept");
    assert!(
        !ah_local_db::history::migration_recorded_beside(&daemon),
        "drop-legacy-history refuses an unverified copy"
    );
    let refused = encrypt_database(&daemon, outside.path()).await;
    assert!(
        refused.as_ref().is_err_and(|message| message.contains("not verified")),
        "encrypt-database refuses while the copy is unverified: {refused:?}"
    );
    assert!(
        ah_local_db::sqlite_file_is_plaintext(&daemon).expect("header"),
        "the refused conversion changed nothing"
    );

    // The record was removed on purpose: the operator deletes the backup.
    // Another open in this process does not check again.
    remove_pre_migration_backup(&daemon).expect("the operator deletes the backup");
    start_the_new_build(&daemon).await;
    let marker = std::fs::read_to_string(marker_beside(&daemon)).expect("a marker");
    assert!(
        marker.starts_with("sds3 copy unverified"),
        "another open in the same process does not check the copy again: {marker:?}"
    );
    assert!(
        !ah_local_db::history::migration_recorded_beside(&daemon),
        "nothing in this process vouches for the copy"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "nothing in this process takes a new backup: {:?}",
        leftover_backup_files(&daemon)
    );

    // The next start checks again, and copies nothing (a copy is recorded,
    // so no new backup is taken either): history.sqlite holds every record
    // daemon.sqlite lists, and no backup is left, so the copy is verified.
    ah_local_db::history::forget_this_process_check_for_tests(&daemon);
    start_the_new_build(&daemon).await;
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the next start checks the copy again and records it verified"
    );
    assert!(
        ah_local_db::history::migration_recorded_beside(&daemon),
        "drop-legacy-history accepts the verified copy"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "no plaintext backup is left: {:?}",
        leftover_backup_files(&daemon)
    );
}

/// #71, at the daemon's start: the daemon's own open of `daemon.sqlite`
/// makes a pre-migration backup an older build left world-readable its
/// owner's alone, before any history open (the first history open, which
/// checks the copy and removes the backup, may come much later).
#[cfg(unix)]
#[tokio::test]
async fn the_daemon_start_makes_a_leftover_backup_owner_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, _) = populate(&daemon).await;
    ah_local_db::history::migration::backup_before_migration(&daemon)
        .expect("an older build's backup");
    let files = leftover_backup_files(&daemon);
    assert_eq!(files.len(), 2, "the backup and its -wal: {files:?}");
    make_world_readable(&files);
    drop(legacy);

    let (db, _) = Database::open_daemon_database(
        &daemon,
        &PoolConfig::default(),
        SymmetricKey::from_bytes([0x6b; 32]),
    )
    .await
    .expect("the daemon's start");
    for file in &files {
        assert_eq!(
            mode_of(file),
            0o600,
            "{} is tightened at the daemon's start",
            file.display()
        );
    }
    db.close().await;
}

/// Write a chat-session record for each of `ids` into the legacy store of
/// `legacy`, as the SDS8 store keeps one beside its transcript. Returns the
/// stored ids.
async fn write_chat_sessions(legacy: &EncryptedHistoryStore, ids: &[&str]) -> Vec<String> {
    let mut stored = Vec::new();
    for (day, id) in (10u32..).zip(ids) {
        let request = UpsertChatSessionRequest {
            session_id: (*id).to_string(),
            // A local chat: no provider account to record.
            provider: "local".to_string(),
            profile_name: "default".to_string(),
            provider_conversation_id: Some(format!("conversation-{id}")),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            created_at: format!("2026-11-{day:02}T08:00:00Z"),
            updated_at: format!("2026-11-{day:02}T09:00:00Z"),
            payload: ChatConversationPayload {
                title: format!("chat {id}"),
                provider_url: None,
                model: None,
                turns: vec![ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content: format!("what the session {id} said"),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                }],
                extra_metadata: std::collections::BTreeMap::new(),
            },
            source: None,
            account: None,
        };
        stored.push(legacy.inner().upsert_session(&request).await.expect("write a chat session"));
    }
    stored
}

/// The `history.sqlite` beside `daemon`, opened under the history key.
async fn open_history_beside(daemon: &std::path::Path) -> Fts5HistoryStore {
    Fts5HistoryStore::open(
        &ah_local_db::history::history_database_path_beside(daemon),
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite")
}

/// Whether `history.sqlite` beside `daemon` holds the chat-session record `id`.
async fn history_holds_session(daemon: &std::path::Path, id: &str) -> bool {
    let target = open_history_beside(daemon).await;
    sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ?")
        .bind(id)
        .fetch_optional(target.pool())
        .await
        .expect("read history.sqlite")
        .is_some()
}

/// Whether `history.sqlite` beside `daemon` records the chat-session record
/// `id` as removed on purpose: a tombstone, with its reason.
async fn history_tombstone(daemon: &std::path::Path, id: &str) -> Option<String> {
    let target = open_history_beside(daemon).await;
    sqlx::query_scalar("SELECT reason FROM chat_session_tombstones WHERE session_id = ?")
        .bind(id)
        .fetch_optional(target.pool())
        .await
        .expect("read the tombstones")
}

/// #71, a session deleted at the new build's delete time. The first copy has
/// taken two chat-session records over and stopped before its marker; the
/// user deletes one of the sessions, which the session index removes and
/// records in a tombstone. The next open resumes the copy: it does not bring
/// the record back from daemon.sqlite's legacy table, which still holds it,
/// and the check does not count it as missing, so the copy is verified and
/// the backup, which holds the record too, is removed.
#[tokio::test]
async fn a_session_deleted_before_the_copy_finished_is_not_copied_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, _) = populate(&daemon).await;
    let ids = write_chat_sessions(&legacy, &["chat-kept", "chat-deleted"]).await;
    let (kept, deleted) = (ids[0].clone(), ids[1].clone());
    ah_local_db::history::migration::backup_before_migration(&daemon).expect("the copy's backup");
    let target = open_history_beside(&daemon).await;
    copy_conversations(&legacy, &target)
        .await
        .expect("a copy without its marker yet");
    let org: String = sqlx::query_scalar("SELECT org_id FROM chat_sessions WHERE session_id = ?")
        .bind(&deleted)
        .fetch_one(target.pool())
        .await
        .expect("the copied record");
    let mut conn = target.pool().acquire().await.expect("a connection");
    target
        .delete_session_index(&mut conn, &org, &deleted)
        .await
        .expect("the user deletes the session");
    drop(conn);
    drop(target);
    drop(legacy);
    assert!(!marker_beside(&daemon).exists(), "no copy is recorded yet");

    start_the_new_build(&daemon).await;

    assert!(
        !history_holds_session(&daemon, &deleted).await,
        "the deleted session is not copied back"
    );
    assert!(
        history_holds_session(&daemon, &kept).await,
        "the other one is there"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the deleted session does not count as missing"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "the backup is removed: {:?}",
        leftover_backup_files(&daemon)
    );
    assert_eq!(
        history_tombstone(&daemon, &deleted).await.as_deref(),
        Some("removed"),
        "the deletion recorded the removal"
    );
}

/// How `daemon.sqlite` records a session's deletion, if at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeletionRecord {
    /// Not at all: a deletion before `session_deletions` existed, or on a
    /// hosted server, which does not write it.
    None,
    /// A `session_deletions` row, which a single-user server writes in the
    /// transaction that deletes the session.
    SessionDeletions,
    /// A `direct_session_deletions` row, kept until the session's origin
    /// acknowledges the deletion.
    DirectSessionDeletions,
}

/// What an older build left on a host it migrated, with a session deleted
/// since: two chat-session records copied, that build's unchecked marker, and
/// one record removed from history.sqlite by that build's deletion, which
/// recorded nothing there; `daemon.sqlite` records the deletion as `recorded`
/// says. With `dropped`, the legacy tables were dropped since, as on the hub.
/// Returns the kept and the deleted session's ids.
async fn older_build_deleted_a_session(
    daemon: &std::path::Path,
    dropped: bool,
    recorded: DeletionRecord,
) -> (String, String) {
    let (legacy, _) = populate(daemon).await;
    let ids = write_chat_sessions(&legacy, &["chat-kept", "chat-deleted"]).await;
    ah_local_db::history::migration::backup_before_migration(daemon)
        .expect("the older build's backup");
    let target = open_history_beside(daemon).await;
    copy_conversations(&legacy, &target).await.expect("the older build's copy");
    std::fs::write(marker_beside(daemon), b"sds3 copy complete\n")
        .expect("the older build's marker");
    let org: String = sqlx::query_scalar("SELECT org_id FROM chat_sessions WHERE session_id = ?")
        .bind(&ids[1])
        .fetch_one(target.pool())
        .await
        .expect("the copied record");
    sqlx::query("DELETE FROM chat_sessions WHERE session_id = ?")
        .bind(&ids[1])
        .execute(target.pool())
        .await
        .expect("the older build deletes the session");
    drop(target);
    drop(legacy);
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let deleted_at = "2026-12-06T10:00:00Z";
    match recorded {
        DeletionRecord::None => {}
        DeletionRecord::SessionDeletions => {
            sqlx::query(
                "INSERT INTO session_deletions (session_id, org_id, deleted_at) VALUES (?, ?, ?)",
            )
            .bind(&ids[1])
            .bind(&org)
            .bind(deleted_at)
            .execute(db.pool())
            .await
            .expect("the deletion's record");
        }
        DeletionRecord::DirectSessionDeletions => {
            sqlx::query(
                "INSERT INTO direct_session_deletions \
                 (org_id, session_id, origin_device_id, deleted_at) VALUES (?, ?, ?, ?)",
            )
            .bind(&org)
            .bind(&ids[1])
            .bind("device-fixture")
            .bind(deleted_at)
            .execute(db.pool())
            .await
            .expect("the deletion's record");
        }
    }
    if dropped {
        ah_local_db::history::migration::drop_legacy_history_tables_only(db.pool())
            .await
            .expect("drop the legacy tables");
    }
    db.close().await;
    (ids[0].clone(), ids[1].clone())
}

/// Whether `daemon.sqlite`'s legacy `chat_sessions` holds the record `id`.
async fn legacy_table_holds_session(daemon: &std::path::Path, id: &str) -> bool {
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let row = sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ?")
        .bind(id)
        .fetch_optional(db.pool())
        .await
        .expect("read the legacy table");
    db.close().await;
    row.is_some()
}

/// What this build's first start must leave after
/// [`older_build_deleted_a_session`] with a deletion record: the deleted
/// session still deleted, the copy verified, no backup, and the removal
/// recorded (a backfilled tombstone).
async fn assert_the_deleted_session_stays_deleted(
    daemon: &std::path::Path,
    kept: &str,
    deleted: &str,
) {
    assert!(
        !history_holds_session(daemon, deleted).await,
        "the deleted session is not copied back"
    );
    assert!(
        history_holds_session(daemon, kept).await,
        "the other one is there"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the deleted session does not count as missing"
    );
    assert!(
        leftover_backup_files(daemon).is_empty(),
        "the plaintext backup is removed: {:?}",
        leftover_backup_files(daemon)
    );
    assert_eq!(
        history_tombstone(daemon, deleted).await.as_deref(),
        Some("backfilled"),
        "the removal the older build did not record is recorded"
    );
}

/// #71, a host an older build migrated, with the legacy tables in place: a
/// session the user deleted since, whose deletion `daemon.sqlite` records
/// (here a direct session's deletion its origin has not acknowledged yet),
/// stays deleted and does not keep the copy unverified. This build's first
/// start records the removal, so the copy does not bring the record back
/// although the legacy table still holds it, verifies the copy and removes
/// the backup.
#[tokio::test]
async fn a_session_deleted_on_a_host_an_older_build_migrated_stays_deleted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (kept, deleted) =
        older_build_deleted_a_session(&daemon, false, DeletionRecord::DirectSessionDeletions).await;

    start_the_new_build(&daemon).await;

    assert_the_deleted_session_stays_deleted(&daemon, &kept, &deleted).await;
    assert!(
        legacy_table_holds_session(&daemon, &deleted).await,
        "the legacy table still holds the record: the online path drops nothing"
    );
}

/// #71, the hub's case: an older build migrated it, `drop-legacy-history`
/// dropped the legacy tables, and the backup is the only other copy of a
/// session the user deleted since, whose deletion `daemon.sqlite` records
/// (`session_deletions`, as a single-user server writes it). That session
/// does not keep the copy unverified, so the plaintext backup does not stay
/// for ever, and it is not written back from the backup into `daemon.sqlite`
/// either.
#[tokio::test]
async fn on_the_hub_a_session_deleted_since_does_not_keep_the_plaintext_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (kept, deleted) =
        older_build_deleted_a_session(&daemon, true, DeletionRecord::SessionDeletions).await;

    start_the_new_build(&daemon).await;

    assert_the_deleted_session_stays_deleted(&daemon, &kept, &deleted).await;
    assert!(
        !legacy_table_holds_session(&daemon, &deleted).await,
        "the deleted session is not written back from the backup into daemon.sqlite"
    );
}

/// #71, landing-mgr's ruling of 2026-12-11 on fleet-review-1's Medium: a
/// session an older build deleted through the REST server, which left the
/// deletion marker `deleted.json` in the session's recording directory but no
/// row in `daemon.sqlite` (a deletion before `session_deletions` existed, or
/// on a hosted server), stays deleted when the server's open passes its check
/// of those markers ([`TakeoverOptions::deleted_elsewhere`]). The takeover
/// records its removal, so the copy does not bring it back, and on the hub
/// the restore does not write it back into `daemon.sqlite`, where the server
/// would list it again.
#[tokio::test]
async fn a_session_an_older_build_deleted_with_only_a_recording_marker_stays_deleted() {
    for dropped in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon = dir.path().join("daemon.sqlite");
        let (kept, deleted) =
            older_build_deleted_a_session(&daemon, dropped, DeletionRecord::None).await;
        let markers = recordings_marking_deleted(dir.path(), &[&deleted]);

        start_the_new_build_with(&daemon, the_servers_open_with(Some(markers), false)).await;

        assert_the_deleted_session_stays_deleted(&daemon, &kept, &deleted).await;
        assert_eq!(
            legacy_table_holds_session(&daemon, &deleted).await,
            !dropped,
            "dropped={dropped}: the record stays where it was, and is not written back from the \
             backup into dropped legacy tables"
        );
    }
}

/// #71, landing-mgr's ruling of 2026-12-11: only the opener knows of the
/// deletions `daemon.sqlite` does not record (the server's recording
/// markers), so an open without them (the CLI's, `open_history_backend`) only
/// checks the copy an older build recorded. Here the copy lacks a session that
/// build deleted with only a recording marker: the open copies nothing, so
/// the session does not come back, not even into the dropped legacy tables,
/// and the older build's marker and the backup, owner-only, stay for the
/// server's open. That open, in the same process start, then takes the copy
/// over with its markers: the session stays deleted, the copy is verified and
/// the backup removed.
#[tokio::test]
async fn an_open_without_the_servers_deletions_leaves_an_older_copy_to_the_servers_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (kept, deleted) = older_build_deleted_a_session(&daemon, true, DeletionRecord::None).await;
    let markers = recordings_marking_deleted(dir.path(), &[&deleted]);

    start_the_new_build_with(&daemon, HistoryOpenOptions::default()).await;

    assert!(
        !history_holds_session(&daemon, &deleted).await,
        "an open that cannot tell a deleted session from a missed one does not copy it back"
    );
    assert!(
        !legacy_table_holds_session(&daemon, &deleted).await,
        "nor writes it back into daemon.sqlite"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy complete\n",
        "the older build's marker stays for the server's open"
    );
    let kept_files = leftover_backup_files(&daemon);
    assert!(
        kept_files.contains(&backup_path_for(&daemon)),
        "the backup stays: {kept_files:?}"
    );
    #[cfg(unix)]
    for file in &kept_files {
        assert_eq!(mode_of(file), 0o600, "{} is tightened", file.display());
    }
    assert!(!ah_local_db::history::migration_recorded_beside(&daemon));

    start_the_new_build_with(&daemon, the_servers_open_with(Some(markers), false)).await;

    assert_the_deleted_session_stays_deleted(&daemon, &kept, &deleted).await;
    assert!(
        !legacy_table_holds_session(&daemon, &deleted).await,
        "the server's open does not write it back either"
    );
}

/// #71, landing-mgr's ruling of 2026-12-11: a record a host an older build
/// migrated lacks, whose deletion neither `daemon.sqlite` nor the server
/// records, is taken as one that build's copy missed, and is copied, from the
/// legacy tables or, once they are dropped, from the backup. A session that
/// build deleted without any record of it therefore comes back; nothing tells
/// it apart from a missed one. The copy is then verified and the backup
/// removed.
#[tokio::test]
async fn a_session_an_older_build_removed_without_a_deletion_record_is_copied_back() {
    for dropped in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon = dir.path().join("daemon.sqlite");
        let (kept, removed) =
            older_build_deleted_a_session(&daemon, dropped, DeletionRecord::None).await;

        start_the_new_build(&daemon).await;

        assert!(
            history_holds_session(&daemon, &removed).await,
            "dropped={dropped}: a record without a deletion record is copied"
        );
        assert!(
            history_holds_session(&daemon, &kept).await,
            "dropped={dropped}: the other one is there"
        );
        assert_eq!(
            history_tombstone(&daemon, &removed).await,
            None,
            "dropped={dropped}: nothing records it as removed"
        );
        assert_eq!(
            std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
            "sds3 copy verified\n",
            "dropped={dropped}: the copy holds every record, and is verified"
        );
        assert!(
            leftover_backup_files(&daemon).is_empty(),
            "dropped={dropped}: the backup holds nothing history.sqlite lacks, and is removed: \
             {:?}",
            leftover_backup_files(&daemon)
        );
    }
}

/// #71: a record that reached `daemon.sqlite`'s legacy tables after an older
/// build's copy (here an adapter conversation an older binary synced) is
/// taken over at this build's first start, and the copy is then verified. An
/// unchecked copy is not left as it is: a check alone would find the record
/// missing for ever.
#[tokio::test]
async fn a_record_written_after_an_older_builds_copy_is_taken_over() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let originals = left_by_an_older_build(&daemon, 0, false).await;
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
    let account = account();
    legacy
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            account: Some(account),
            conversations: vec![numbered(7)],
            position: Some("p2".to_string()),
            complete: true,
        })
        .await
        .expect("an older binary syncs one more conversation");
    drop(legacy);
    db.close().await;

    start_the_new_build(&daemon).await;

    assert_eq!(
        open_history_beside(&daemon).await.conversation_count().await.expect("count"),
        originals.len() as u64 + 1,
        "the conversation written after the older build's copy is taken over"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "and the copy is verified"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "the backup is removed: {:?}",
        leftover_backup_files(&daemon)
    );
}

/// #71, landing-mgr's ruling of 2026-12-11: a record an older build's copy
/// missed, which only its backup still holds (it left the legacy tables
/// before that copy, and on the hub the tables were dropped since), is
/// written back from the backup and copied at this build's first start. Only
/// then is the backup, which was that record's only other copy, removed.
#[tokio::test]
async fn a_record_an_older_builds_copy_missed_is_copied_from_its_backup() {
    for dropped in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon = dir.path().join("daemon.sqlite");
        let originals = left_by_an_older_build(&daemon, 1, dropped).await;
        assert_eq!(
            open_history_beside(&daemon).await.conversation_count().await.expect("count"),
            originals.len() as u64 - 1,
            "dropped={dropped}: the older build's copy missed one conversation"
        );

        start_the_new_build(&daemon).await;

        assert_eq!(
            open_history_beside(&daemon).await.conversation_count().await.expect("count"),
            originals.len() as u64,
            "dropped={dropped}: the conversation only the backup held is copied"
        );
        assert_eq!(
            std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
            "sds3 copy verified\n",
            "dropped={dropped}: the copy holds every record of the backup, and is verified"
        );
        assert!(
            leftover_backup_files(&daemon).is_empty(),
            "dropped={dropped}: the backup is removed once nothing exists only in it: {:?}",
            leftover_backup_files(&daemon)
        );
        assert!(ah_local_db::history::migration_recorded_beside(&daemon));
    }
}

/// #71, fleet-review-1's Low of 2026-12-11: on the hub, where
/// `drop-legacy-history` had dropped the legacy tables, the takeover writes a
/// record only the backup held back into them; a flag beside `history.sqlite`
/// then says the step must run again, and running it clears the flag. A
/// takeover that writes nothing back raises no flag.
#[tokio::test]
async fn a_takeover_that_refills_the_dropped_legacy_tables_flags_drop_legacy_history_to_run_again()
{
    for lost in [1, 0] {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon = dir.path().join("daemon.sqlite");
        left_by_an_older_build(&daemon, lost, true).await;

        start_the_new_build(&daemon).await;

        assert_eq!(
            std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
            "sds3 copy verified\n",
            "lost={lost}: the copy is taken over and verified"
        );
        assert_eq!(
            legacy_tables_refilled_beside(&daemon),
            lost > 0,
            "lost={lost}: the flag says whether the dropped legacy tables hold records again"
        );
        let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
            .await
            .expect("open daemon.sqlite");
        ah_local_db::history::migration::drop_legacy_history_tables_only(db.pool())
            .await
            .expect("drop-legacy-history again");
        db.close().await;
        assert!(
            !legacy_tables_refilled_beside(&daemon),
            "lost={lost}: running drop-legacy-history again clears the flag"
        );
    }
}

/// #71, a host where the older build also converted `daemon.sqlite` to
/// encryption at rest (`ah server encrypt-database`, which then kept the
/// pre-migration backup): the database is keyed, the backup is the plaintext
/// copy from before, and the legacy tables were dropped, so a record the
/// older build's copy missed exists only in that plaintext backup. The new
/// build's first start reads the backup as plaintext beside the keyed
/// database, writes the record back into the keyed database, copies it,
/// verifies the copy and removes the backup; the database stays keyed.
#[tokio::test]
async fn on_a_converted_host_a_record_only_the_plaintext_backup_holds_is_copied_before_it_goes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("a directory outside the database's");
    let aside = tempfile::tempdir().expect("where the backup waits during the conversion");
    let daemon = dir.path().join("daemon.sqlite");
    let originals = left_by_an_older_build(&daemon, 1, true).await;
    // The older build's conversion neither checked the copy nor removed the
    // backup. This build's refuses that state, so it runs with the backup set
    // aside under a verified marker, and both are then put back as the older
    // build left them.
    let backup_files = leftover_backup_files(&daemon);
    let set_aside = |file: &std::path::Path| aside.path().join(file.file_name().expect("a name"));
    for file in &backup_files {
        std::fs::rename(file, set_aside(file)).expect("set the backup aside");
    }
    std::fs::write(marker_beside(&daemon), b"sds3 copy verified\n")
        .expect("a marker the conversion accepts");
    encrypt_database(&daemon, outside.path())
        .await
        .expect("the older build's conversion");
    for file in &backup_files {
        std::fs::rename(set_aside(file), file).expect("put the backup back");
    }
    std::fs::write(marker_beside(&daemon), b"sds3 copy complete\n")
        .expect("the older build's marker");
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&daemon).expect("header"),
        "daemon.sqlite is keyed"
    );
    assert!(
        ah_local_db::sqlite_file_is_plaintext(&backup_path_for(&daemon)).expect("header"),
        "its backup is the plaintext copy from before the conversion"
    );

    let db = Database::open_sqlite_path_keyed(
        &daemon,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(CONVERSION_KEY),
    )
    .await
    .expect("open the keyed daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    drop(
        ah_local_db::history::open_history_backend_with_options(sync, the_servers_open())
            .await
            .expect("open the history"),
    );
    db.close().await;

    assert_eq!(
        open_history_beside(&daemon).await.conversation_count().await.expect("count"),
        originals.len() as u64,
        "the conversation only the plaintext backup held is copied"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the copy holds every record of the backup, and is verified"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "the plaintext backup is removed: {:?}",
        leftover_backup_files(&daemon)
    );
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&daemon).expect("header"),
        "daemon.sqlite stays keyed"
    );
}

/// #71, FIX A of the lander's assessment: when the check of an older build's
/// copy cannot run (here its backup cannot be read), the older build's
/// marker is kept as it is, not replaced by an unverified one, so the next
/// start takes the copy over and checks it again; the backup is kept, and
/// the later steps refuse meanwhile. Once the backup is gone (the operator
/// removed the unreadable file), the next start takes the copy over and
/// verifies it.
#[tokio::test]
async fn an_older_builds_copy_whose_backup_cannot_be_read_keeps_its_marker_and_the_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let originals = left_by_an_older_build(&daemon, 0, false).await;
    for file in leftover_backup_files(&daemon) {
        std::fs::remove_file(&file).expect("remove a backup file");
    }
    std::fs::write(backup_path_for(&daemon), vec![0x5a; 4096])
        .expect("a backup that is no database");

    start_the_new_build(&daemon).await;

    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy complete\n",
        "the older build's marker is kept, so the next start takes the copy over again"
    );
    assert!(backup_path_for(&daemon).exists(), "the backup is kept");
    assert!(
        !ah_local_db::history::migration_recorded_beside(&daemon),
        "drop-legacy-history refuses meanwhile"
    );

    remove_pre_migration_backup(&daemon).expect("the operator removes the unreadable backup");
    ah_local_db::history::forget_this_process_check_for_tests(&daemon);
    start_the_new_build(&daemon).await;

    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the next start takes the copy over and verifies it"
    );
    assert_eq!(
        open_history_beside(&daemon).await.conversation_count().await.expect("count"),
        originals.len() as u64
    );
}

/// #71, a session the chat-history sync merged into another while the first
/// copy was unfinished. The merge removed the record it merged away from
/// history.sqlite and wrote its alias into daemon.sqlite's sync state; the
/// legacy table still holds it. The next open resumes the copy: the alias
/// accounts for the record, so the copy does not bring it back and the check
/// does not count it as missing, without a tombstone.
#[tokio::test]
async fn a_session_merged_away_before_the_copy_finished_is_not_copied_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, _) = populate(&daemon).await;
    let ids = write_chat_sessions(&legacy, &["chat-winner", "chat-merged"]).await;
    let (winner, merged) = (ids[0].clone(), ids[1].clone());
    ah_local_db::history::migration::backup_before_migration(&daemon).expect("the copy's backup");
    let target = open_history_beside(&daemon).await;
    copy_conversations(&legacy, &target)
        .await
        .expect("a copy without its marker yet");
    // What the sync's merge does to the record it merges away
    // (`chat_history::sync`'s `merge_set`): it drops it from the records'
    // store and points its id at the session it was merged into.
    sqlx::query("DELETE FROM chat_sessions WHERE session_id = ?")
        .bind(&merged)
        .execute(target.pool())
        .await
        .expect("the merge removes the record");
    drop(target);
    drop(legacy);
    let db = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    sqlx::query(
        "INSERT INTO chat_session_aliases (old_session_id, session_id, merged_at) VALUES (?, ?, ?)",
    )
    .bind(&merged)
    .bind(&winner)
    .bind("2026-11-20T10:00:00Z")
    .execute(db.pool())
    .await
    .expect("the merge records the alias");
    db.close().await;

    start_the_new_build(&daemon).await;

    assert!(
        !history_holds_session(&daemon, &merged).await,
        "the merged-away session is not copied back"
    );
    assert!(
        history_holds_session(&daemon, &winner).await,
        "the session it went into is there"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the merged-away session does not count as missing"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "the backup is removed: {:?}",
        leftover_backup_files(&daemon)
    );
    assert_eq!(
        history_tombstone(&daemon, &merged).await,
        None,
        "the alias accounts for it, not a tombstone"
    );
}

/// #71, the bound of the delete-time tombstone: a session-index delete that
/// removes nothing (no such entry in the organisation it names) records
/// nothing. Such a call, under another organisation's id, must not keep a
/// record from being copied or vouch for one the copy lacks; a record the
/// store holds is not removed by it, and keeps no tombstone either.
#[tokio::test]
async fn a_delete_that_removes_nothing_records_no_tombstone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, _) = populate(&daemon).await;
    let ids = write_chat_sessions(&legacy, &["chat-elsewhere"]).await;
    let id = ids[0].clone();
    drop(legacy);
    let target = open_history_beside(&daemon).await;
    let mut conn = target.pool().acquire().await.expect("a connection");
    target
        .delete_session_index(&mut conn, "another-org", &id)
        .await
        .expect("a delete of an entry the store lacks");
    drop(conn);
    drop(target);
    assert_eq!(
        history_tombstone(&daemon, &id).await,
        None,
        "nothing was removed"
    );

    start_the_new_build(&daemon).await;

    assert!(
        history_holds_session(&daemon, &id).await,
        "the record is copied"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n"
    );
    let target = open_history_beside(&daemon).await;
    let mut conn = target.pool().acquire().await.expect("a connection");
    target
        .delete_session_index(&mut conn, "another-org", &id)
        .await
        .expect("a delete under an organisation the entry is not in");
    drop(conn);
    drop(target);
    assert!(
        history_holds_session(&daemon, &id).await,
        "the record is still there"
    );
    assert_eq!(
        history_tombstone(&daemon, &id).await,
        None,
        "nothing was removed"
    );
}

/// #71, fleet-review-1's Low (a plain unlink): removing the backup empties
/// each of its files that holds records before unlinking it, so a process
/// that still has the backup open reads nothing further. SQLite's WAL index
/// (`-shm`), which holds no record, is only unlinked. Another name for the
/// same content (a hard link) keeps it, and so does the target of a symbolic
/// link put in a backup file's place.
#[cfg(unix)]
#[test]
fn removing_the_backup_empties_it_for_a_reader_that_still_has_it_open() {
    use std::io::{Read as _, Seek as _};
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let files = backup_files_for(&daemon);
    let wal_index = files
        .iter()
        .find(|file| file.to_string_lossy().ends_with("-shm"))
        .expect("the WAL index")
        .clone();
    for file in &files {
        std::fs::write(file, b"plaintext records").expect("a backup file");
    }
    let mut readers: Vec<std::fs::File> = files
        .iter()
        .map(|file| std::fs::File::open(file).expect("open a backup file"))
        .collect();

    assert_eq!(remove_pre_migration_backup(&daemon).expect("remove"), files);

    for (file, reader) in files.iter().zip(&mut readers) {
        let mut left = Vec::new();
        reader.rewind().expect("rewind");
        reader.read_to_end(&mut left).expect("read what is left");
        let expected: &[u8] = if *file == wal_index {
            b"plaintext records"
        } else {
            b""
        };
        assert_eq!(
            left,
            expected,
            "{}: what a process that still has it open reads",
            file.display()
        );
    }

    // Another name for the backup's content, and a link in the -wal's place.
    let backup = &files[0];
    let elsewhere = dir.path().join("kept-by-the-operator.bak");
    std::fs::write(backup, b"plaintext records").expect("the backup again");
    std::fs::hard_link(backup, &elsewhere).expect("a second name");
    let target = dir.path().join("not-a-backup.txt");
    std::fs::write(&target, b"someone else's").expect("a file elsewhere");
    std::os::unix::fs::symlink(&target, &files[1]).expect("a link in the -wal's place");

    remove_pre_migration_backup(&daemon).expect("remove again");

    assert_eq!(
        std::fs::read(&elsewhere).expect("the second name"),
        b"plaintext records",
        "a hard link elsewhere keeps the content"
    );
    assert_eq!(
        std::fs::read(&target).expect("the link's target"),
        b"someone else's",
        "the target of a link is not emptied"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "every backup file, the link included, is removed: {:?}",
        leftover_backup_files(&daemon)
    );
}

/// The warnings `ah_local_db` logs on this thread while installed, each as
/// its fields, the message first (`#[tokio::test]` polls every future of the
/// test on its own thread).
#[derive(Clone, Default)]
struct Warnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl Warnings {
    fn logged(&self) -> Vec<String> {
        self.0.lock().expect("the warnings").clone()
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let metadata = event.metadata();
        if *metadata.level() != tracing::Level::WARN
            || !metadata.target().starts_with("ah_local_db")
        {
            return;
        }
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write as _;
                let _ = write!(self.0, " {}={value:?}", field.name());
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0.lock().expect("the warnings").push(fields.0);
    }
}

/// #71, fleet-review-1's Low of 2026-12-11: when the takeover of an older
/// build's copy stops at a record it cannot read, the warning names that
/// record and the way out (the takeover's skip option), so the operator can
/// act on it rather than watch every start fail.
#[tokio::test]
async fn a_takeover_stopped_by_a_record_it_cannot_read_names_the_record_and_the_way_out() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    left_by_an_older_build(&daemon, 1, true).await;
    let damaged = damage_the_backup_only_conversation(&daemon).await;
    let warnings = Warnings::default();
    let capture =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));

    start_the_new_build(&daemon).await;
    drop(capture);

    let logged = warnings.logged();
    let failed = logged
        .iter()
        .find(|warning| {
            warning.contains("could not take over and check the copy an older build recorded")
        })
        .unwrap_or_else(|| panic!("the failed takeover is logged: {logged:#?}"));
    assert!(
        failed.contains(&format!(
            "adapter conversation {damaged} could not be copied"
        )),
        "the warning names the record the takeover stopped at: {failed}"
    );
    assert!(
        failed.contains("skip_unreadable_records"),
        "and the way out: {failed}"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("the marker"),
        "sds3 copy complete\n",
        "the older build's marker stays for the next start"
    );
}

/// #71, fleet-review-1's Low D: once this build has recorded a copy, an
/// unverified one included, nothing is copied again and no backup is taken,
/// and only a copy an older build recorded is taken over. On a host whose
/// copy this build recorded unverified, with the legacy tables in place, a
/// chat-session record they list that `history.sqlite` lacks, with no record
/// of its removal anywhere, stays out of `history.sqlite`, even through the
/// server's open, which could take a copy over; no backup is taken, and the
/// copy is recorded unverified again.
#[tokio::test]
async fn an_unverified_copy_is_neither_copied_again_nor_taken_over() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (kept, missing) = older_build_deleted_a_session(&daemon, false, DeletionRecord::None).await;
    // This build recorded the copy, unverified, and its backup is gone since.
    std::fs::write(
        marker_beside(&daemon),
        b"sds3 copy unverified: 1 chat-session record missing\n",
    )
    .expect("an unverified marker");
    remove_pre_migration_backup(&daemon).expect("remove the backup");

    start_the_new_build(&daemon).await;

    assert!(
        !history_holds_session(&daemon, &missing).await,
        "a copy this build recorded is not copied again, nor taken over"
    );
    assert!(
        history_holds_session(&daemon, &kept).await,
        "the other one is there"
    );
    assert_eq!(
        history_tombstone(&daemon, &missing).await,
        None,
        "nothing records it as removed"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "no backup is taken: {:?}",
        leftover_backup_files(&daemon)
    );
    let marker = std::fs::read_to_string(marker_beside(&daemon)).expect("the marker");
    assert!(
        marker.starts_with("sds3 copy unverified: "),
        "the copy is still unverified: {marker:?}"
    );
    assert!(
        legacy_table_holds_session(&daemon, &missing).await,
        "the legacy table keeps the record for the operator"
    );
}

/// #71, fleet-review-1's Low C: an older build's copy on a host whose
/// `daemon.sqlite` was converted to encryption at rest before that build's
/// SDS3 migration ran, so its pre-migration backup is a copy of the keyed
/// file, keyed under the same key. A conversation left the legacy tables
/// after the backup and before the copy, and the legacy tables were then
/// dropped, so it exists only in that keyed backup. The new build's first
/// start reads the backup on its first attempt, attached under the main
/// database's key (SQLCipher's `ATTACH` without `KEY`), not as plaintext:
/// it writes the conversation back, copies it, verifies the copy and
/// removes the backup.
#[tokio::test]
async fn on_a_converted_host_a_backup_keyed_under_the_databases_key_is_read_before_it_goes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("a directory outside the database's");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, originals) = populate(&daemon).await;
    drop(legacy);
    // No copy is recorded and no pre-migration backup exists yet, so the
    // conversion goes ahead before any SDS3 migration.
    encrypt_database(&daemon, outside.path())
        .await
        .expect("the conversion of daemon.sqlite");

    // The older build's migration on the keyed database: its backup (a copy
    // of the keyed file), a conversation leaving the legacy tables before its
    // copy, the copy, its marker, and then drop-legacy-history on that marker.
    ah_local_db::history::migration::backup_before_migration(&daemon)
        .expect("the older build's backup");
    let db = Database::open_sqlite_path_keyed(
        &daemon,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(CONVERSION_KEY),
    )
    .await
    .expect("open the keyed daemon.sqlite");
    sqlx::query(
        "DELETE FROM history_conversations WHERE conversation_id IN \
         (SELECT conversation_id FROM history_conversations ORDER BY conversation_id LIMIT 1)",
    )
    .execute(db.pool())
    .await
    .expect("remove a legacy conversation");
    let legacy = EncryptedHistoryStore::new(
        EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open chat store"),
    );
    let target = Fts5HistoryStore::open(
        &ah_local_db::history::history_database_path_beside(&daemon),
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open target");
    copy_conversations(&legacy, &target).await.expect("the older build's copy");
    drop(target);
    drop(legacy);
    std::fs::write(marker_beside(&daemon), b"sds3 copy complete\n")
        .expect("the older build's marker");
    ah_local_db::history::migration::drop_legacy_history_tables_only(db.pool())
        .await
        .expect("drop the legacy tables");
    db.close().await;
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&daemon).expect("header"),
        "daemon.sqlite is keyed"
    );
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&backup_path_for(&daemon)).expect("header"),
        "its backup is a copy of the keyed file"
    );
    assert_eq!(
        open_history_beside(&daemon).await.conversation_count().await.expect("count"),
        originals.len() as u64 - 1,
        "the older build's copy lacks the conversation only the backup holds"
    );

    let db = Database::open_sqlite_path_keyed(
        &daemon,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(CONVERSION_KEY),
    )
    .await
    .expect("open the keyed daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open chat store");
    drop(
        ah_local_db::history::open_history_backend_with_options(sync, the_servers_open())
            .await
            .expect("open the history"),
    );
    db.close().await;

    assert_eq!(
        open_history_beside(&daemon).await.conversation_count().await.expect("count"),
        originals.len() as u64,
        "the conversation only the keyed backup held is copied"
    );
    assert_eq!(
        std::fs::read_to_string(marker_beside(&daemon)).expect("a marker"),
        "sds3 copy verified\n",
        "the copy holds every record of the keyed backup, and is verified"
    );
    assert!(
        leftover_backup_files(&daemon).is_empty(),
        "the keyed backup is removed: {:?}",
        leftover_backup_files(&daemon)
    );
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&daemon).expect("header"),
        "daemon.sqlite stays keyed"
    );
}
