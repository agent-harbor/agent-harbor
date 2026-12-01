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
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatOriginFilter, ChatRole, ChatSurface,
    ChatTurn, EncryptedChatHistoryStore, SessionKindFilter, UpsertChatSessionRequest,
};
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, MESSAGES_SOURCE,
};
use ah_local_db::history::migration::{
    CopyPacing, LEGACY_HISTORY_TABLES, LegacyHistoryDrop, backup_path_for, copy_conversations,
    copy_conversations_paced, drop_legacy_history_tables_after_parity, migrate_history,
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

/// A chat session (Agent Harbor's own source) of the legacy store, written
/// through the chat-session seam as a daemon writes it: a WebUI chat of the
/// `local` provider, which needs no account (a backfill provider's chat
/// does, `specs/Chat-History-Sync-State.md` §4.4 invariant 1).
fn chat_session(session_id: &str, title: &str, updated_at: &str) -> UpsertChatSessionRequest {
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: "local".to_string(),
        profile_name: "default".to_string(),
        provider_conversation_id: None,
        origin: ChatOrigin::Human {
            surface: ChatSurface::Webui,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-10-20T08:00:00Z".to_string(),
        updated_at: updated_at.to_string(),
        payload: ChatConversationPayload {
            title: title.to_string(),
            provider_url: None,
            model: Some("fixture-model".to_string()),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: format!("a question about {title}"),
                created_at: Some("2026-10-20T08:00:00+00:00".to_string()),
                model: None,
                citations: Vec::new(),
            }],
            extra_metadata: std::collections::BTreeMap::new(),
        },
        source: None,
        account: None,
    }
}

/// The id the legacy store keeps the messages conversation titled `title`
/// under: it mints adapter ids under its own key, so the id is not the one
/// the transcript was written with.
async fn conversation_id_titled(legacy: &EncryptedHistoryStore, title: &str) -> String {
    legacy
        .conversations(&messages_filter(), 100)
        .await
        .expect("list the legacy conversations")
        .into_iter()
        .find(|conversation| conversation.title == title)
        .unwrap_or_else(|| panic!("no legacy conversation titled {title:?}"))
        .id
}

/// The SDS8 store over `daemon`, as a server opens it.
async fn open_legacy(daemon: &std::path::Path) -> (Database, EncryptedChatHistoryStore) {
    let db = Database::open_sqlite_path(daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let store = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the SDS8 store");
    (db, store)
}

/// `history.sqlite` beside `daemon`, under the key every opener derives.
async fn open_target(daemon: &std::path::Path) -> Fts5HistoryStore {
    Fts5HistoryStore::open(
        &ah_local_db::history::history_database_path_beside(daemon),
        ah_local_db::history::history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite")
}

/// The legacy history tables `daemon.sqlite` still has.
async fn legacy_tables_present(pool: &sqlx::AnyPool) -> Vec<String> {
    let mut present = Vec::new();
    for table in LEGACY_HISTORY_TABLES {
        let found: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(table)
        .fetch_one(pool)
        .await
        .expect("read sqlite_master");
        if found != 0 {
            present.push(table.to_string());
        }
    }
    present
}

/// FHA-M2 (`milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`):
/// the legacy history tables the SDS3 cutover copied are dropped only when
/// `history.sqlite` holds every legacy row. On a partial copy (rows written
/// to the legacy tables after the copy ran, as an older binary or an
/// interrupted copy leaves them) the drop refuses and names what is missing;
/// once the copy has caught up it drops every legacy table, does not
/// `VACUUM` (the space is a deployment's to reclaim), and the server's own
/// open then serves the whole history from `history.sqlite`.
#[tokio::test]
async fn legacy_history_tables_are_dropped_only_after_parity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, adapter_originals) = populate(&daemon).await;
    let sessions = legacy.inner().clone();
    // A second handle on daemon.sqlite, for the test's own reads.
    let probe = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite to inspect it");
    sessions
        .upsert_session(&chat_session(
            "chat-heron",
            "heron migration routes",
            "2026-10-20T09:00:00Z",
        ))
        .await
        .expect("write a legacy chat session");

    // The first copy runs, then more history reaches the legacy tables: a
    // chat session and an adapter conversation the copy never saw.
    let target = open_target(&daemon).await;
    copy_conversations(&legacy, &target).await.expect("first copy");
    sessions
        .upsert_session(&chat_session(
            "chat-lantern",
            "lantern paper folding",
            "2026-10-21T09:00:00Z",
        ))
        .await
        .expect("write a legacy chat session after the copy");
    let late = convo(
        "2026-10-24",
        "late kingfisher sighting",
        "a kingfisher dives",
    );
    legacy
        .write_sync_page(SyncPage {
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account().partition()),
            account: Some(account()),
            conversations: vec![late],
            position: Some("p2".to_string()),
            complete: true,
        })
        .await
        .expect("write a legacy conversation after the copy");
    let late_id = conversation_id_titled(&legacy, "late kingfisher sighting").await;

    let refused = drop_legacy_history_tables_after_parity(&legacy, &target)
        .await
        .expect("the parity check runs");
    let LegacyHistoryDrop::Refused(report) = refused else {
        panic!("a partial copy must refuse the drop, got {refused:?}");
    };
    assert_eq!(report.sessions_missing, 1, "{report}");
    assert_eq!(report.conversations_missing, 1, "{report}");
    assert_eq!(
        report.sessions_stale + report.conversations_stale,
        0,
        "{report}"
    );
    assert!(!report.holds());
    assert_eq!(
        legacy_tables_present(probe.pool()).await.len(),
        LEGACY_HISTORY_TABLES.len(),
        "a refused drop leaves every legacy table"
    );
    let legacy_sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chat_sessions")
        .fetch_one(probe.pool())
        .await
        .expect("count legacy sessions");
    assert_eq!(legacy_sessions, 2, "and every legacy row");

    // The copy catches up (it copies what is missing, by id); parity holds
    // and the drop goes ahead.
    copy_conversations(&legacy, &target).await.expect("catch-up copy");
    let pages_before: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(probe.pool())
        .await
        .expect("page count");
    let dropped = drop_legacy_history_tables_after_parity(&legacy, &target)
        .await
        .expect("the drop runs");
    let LegacyHistoryDrop::Dropped(report) = dropped else {
        panic!("full parity must drop the legacy tables, got {dropped:?}");
    };
    assert!(report.holds(), "{report}");
    assert_eq!(report.sessions, 2, "{report}");
    assert_eq!(
        report.conversations,
        adapter_originals.len() as u64 + 1,
        "{report}"
    );
    assert!(
        legacy_tables_present(probe.pool()).await.is_empty(),
        "every legacy history table is dropped"
    );
    // No VACUUM: the file keeps its pages, the freed ones on the freelist.
    let pages_after: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(probe.pool())
        .await
        .expect("page count");
    let free: i64 = sqlx::query_scalar("PRAGMA freelist_count")
        .fetch_one(probe.pool())
        .await
        .expect("freelist count");
    assert_eq!(pages_after, pages_before, "the drop does not VACUUM");
    assert!(free > 0, "the dropped tables' pages are free, not returned");
    drop((legacy, sessions, target));

    // The server starts on the shrunk daemon.sqlite (its open recreates the
    // legacy tables empty, finds nothing to migrate) and serves the history
    // from history.sqlite.
    let (_db, sync) = open_legacy(&daemon).await;
    let backend = ah_local_db::history::open_history_backend(sync)
        .await
        .expect("the server opens the history after the drop");
    let mut titles: Vec<String> = backend
        .sessions()
        .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 100)
        .await
        .expect("list the chat sessions")
        .into_iter()
        .map(|session| session.payload.title)
        .collect();
    titles.sort();
    assert_eq!(
        titles,
        vec!["heron migration routes", "lantern paper folding"],
        "every chat session is served"
    );
    let history = backend.history();
    for original in &adapter_originals {
        let served = history
            .transcript(&original.conversation.id, &messages_filter())
            .await
            .expect("read a conversation")
            .expect("every adapter conversation is served");
        assert_eq!(served.messages.len(), original.messages.len());
    }
    assert!(
        history
            .transcript(&late_id, &messages_filter())
            .await
            .expect("read the late conversation")
            .is_some(),
        "the conversation written after the first copy is served"
    );
}

/// The copy skips a session it already has, so an update a legacy writer
/// makes after the copy (an older binary still writing `daemon.sqlite`) never
/// reaches `history.sqlite`. The drop must refuse it as stale, even after the
/// copy runs again, rather than lose the update.
#[tokio::test]
async fn a_legacy_update_after_the_copy_refuses_the_drop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let (legacy, _) = populate(&daemon).await;
    let sessions = legacy.inner().clone();
    // A second handle on daemon.sqlite, for the test's own reads.
    let probe = Database::open_sqlite_path(&daemon, &PoolConfig::default())
        .await
        .expect("open daemon.sqlite to inspect it");
    sessions
        .upsert_session(&chat_session(
            "chat-heron",
            "heron notes",
            "2026-10-20T09:00:00Z",
        ))
        .await
        .expect("write a legacy chat session");
    let target = open_target(&daemon).await;
    copy_conversations(&legacy, &target).await.expect("copy");

    sessions
        .upsert_session(&chat_session(
            "chat-heron",
            "heron notes, revised",
            "2026-10-22T09:00:00Z",
        ))
        .await
        .expect("update the legacy session after the copy");
    copy_conversations(&legacy, &target).await.expect("copy again");

    let outcome = drop_legacy_history_tables_after_parity(&legacy, &target)
        .await
        .expect("the parity check runs");
    let LegacyHistoryDrop::Refused(report) = outcome else {
        panic!("a legacy update newer than its copy must refuse the drop, got {outcome:?}");
    };
    assert_eq!(report.sessions_stale, 1, "{report}");
    assert_eq!(report.sessions_missing, 0, "{report}");
    assert_eq!(
        legacy_tables_present(probe.pool()).await.len(),
        LEGACY_HISTORY_TABLES.len()
    );
}
