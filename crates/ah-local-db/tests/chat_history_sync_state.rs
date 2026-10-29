// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR6 and HBR8 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! the open-time duplicate merge and seeding of the per-conversation sync
//! state (`specs/Chat-History-Sync-State.md` §6), by account key, and the
//! per-profile status columns (§7.1).
//!
//! Every test runs the real `EncryptedChatHistoryStore` against a real SQLite
//! file in a temporary directory, closes it and opens it again, as the CLI
//! and the daemon do. There are no mocks.
//!
//! **Stores holding duplicates.** Two `chat_sessions` rows of one
//! conversation of one account, under two profile-keyed session ids and
//! without sync rows, are what the one-time account-key migration leaves for
//! the next open to merge (`specs/Chat-History-Account-Key-Migration.md` §8:
//! two emails of one person mapped to one key). The fixture writes each
//! session through today's `upsert_session` (so its sealed blobs, blind index
//! and columns are exactly what the store writes; the blobs' AEAD data binds
//! the session id, origin and provider, not the conversation id or the
//! account), with a temporary conversation id so that the write path does not
//! resolve it to the first row; it then sets the routing columns with SQL and
//! deletes the sync rows.
//!
//! Fixtures use invented identities only (`avery.example@example.test`, …).

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_local_db::chat_history::{
    BackfillOutcomeRecord, ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole,
    ChatSessionAccount, ChatSourceCapture, ChatSurface, ChatTurn, EncryptedChatHistoryStore,
    SweepReason, SymmetricKey, UpsertChatSessionRequest,
};
use ah_local_db::{Database, PoolConfig};
use sqlx::Row;
use test_log::TestLog;

const AVERY: &str = "avery.example@example.test";
const BLAKE: &str = "blake.example@example.test";
/// Invented ChatGPT `user.id`s (`specs/Chat-History-Sync-State.md` §4.1.2).
const AVERY_KEY: &str = "id:user-Ex4mpleAcc0untId0000000a";
const BLAKE_KEY: &str = "id:user-Ex4mpleAcc0untId0000000b";
const KEY: [u8; 32] = [42u8; 32];

struct TestDb {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl TestDb {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        Self { _dir: dir, path }
    }

    async fn database(&self) -> Database {
        open_database(&self.path).await
    }

    /// Open the store as the CLI does: the schema, merge and seeding run in
    /// this call.
    async fn open(&self) -> (Database, EncryptedChatHistoryStore) {
        let db = self.database().await;
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .expect("open the chat history store");
        (db, store)
    }
}

async fn open_database(path: &Path) -> Database {
    Database::open(
        &format!("sqlite:{}", path.display()),
        &PoolConfig {
            min_connections: 1,
            max_connections: 2,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open the SQLite database")
}

struct Fixture<'a> {
    session_id: &'a str,
    profile: &'a str,
    conversation: &'a str,
    /// `(account key, label)`.
    account: (&'a str, &'a str),
    updated_at: &'a str,
    captured: bool,
    body: &'a str,
}

fn request(f: &Fixture<'_>, conversation: &str) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    extra_metadata.insert("account_email".to_string(), f.account.1.to_string());
    UpsertChatSessionRequest {
        session_id: f.session_id.to_string(),
        provider: "chatgpt".to_string(),
        profile_name: f.profile.to_string(),
        provider_conversation_id: Some(conversation.to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-09-01T08:00:00.000Z".to_string(),
        updated_at: f.updated_at.to_string(),
        payload: ChatConversationPayload {
            title: format!("Invented {}", f.conversation),
            provider_url: None,
            model: None,
            turns: vec![
                ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content: format!("question about {}", f.conversation),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
                ChatTurn {
                    turn_index: 1,
                    role: ChatRole::Assistant,
                    content: f.body.to_string(),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
            ],
            extra_metadata,
        },
        source: f.captured.then(|| ChatSourceCapture {
            provider: "chatgpt".to_string(),
            schema: "chatgpt.invented-capture/v1".to_string(),
            captured_at: "2026-09-01T09:00:00.000Z".to_string(),
            body: format!("{{\"answer\":\"{}\"}}", f.body),
        }),
        account: Some(ChatSessionAccount {
            account_key: f.account.0.to_string(),
            label: Some(f.account.1.to_string()),
        }),
    }
}

/// Write `fixtures` as a store holding duplicates (see the module docs), with
/// an FTS snapshot naming every session.
async fn write_store_with_duplicates(db: &TestDb, fixtures: &[Fixture<'_>]) {
    let (database, store) = db.open().await;
    for (i, f) in fixtures.iter().enumerate() {
        let staging = format!("staging-{i}");
        store
            .upsert_session(&request(f, &staging))
            .await
            .expect("write a fixture session");
        sqlx::query("UPDATE chat_sessions SET provider_conversation_id = ? WHERE session_id = ?")
            .bind(f.conversation)
            .bind(f.session_id)
            .execute(database.pool())
            .await
            .expect("set the fixture's conversation id");
    }
    store.save_fts_snapshot("latest").await.expect("save an FTS snapshot");
    for table in ["chat_sync_listings", "chat_sync_conversations"] {
        sqlx::query(&format!("DELETE FROM {table}"))
            .execute(database.pool())
            .await
            .expect("delete the sync rows");
    }
}

async fn strings(database: &Database, sql: &str) -> Vec<String> {
    sqlx::query(sql)
        .fetch_all(database.pool())
        .await
        .expect("query the store")
        .iter()
        .map(|row| row.try_get::<String, _>(0).expect("text column"))
        .collect()
}

async fn count(database: &Database, sql: &str) -> i64 {
    sqlx::query(sql)
        .fetch_one(database.pool())
        .await
        .expect("count")
        .try_get::<i64, _>(0)
        .expect("integer")
}

/// Everything the open-time steps could change, as text, for "a second open
/// changes nothing".
async fn snapshot(database: &Database) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT session_id || '|' || COALESCE(account_key, '-') || '|' || COALESCE(account_email, '-') \
         || '|' || provider_conversation_id || '|' || hex(content_hash) || '|' \
         || COALESCE(hex(encrypted_source_blob), '-') FROM chat_sessions ORDER BY session_id",
        "SELECT old_session_id || '>' || session_id || '@' || merged_at FROM chat_session_aliases \
         ORDER BY old_session_id",
        "SELECT provider || '|' || account_key || '|' || provider_conversation_id || '|' || body_state \
         || '|' || COALESCE(session_id, '-') || '|' || COALESCE(fetched_remote_updated_at, '-') \
         FROM chat_sync_conversations ORDER BY provider, account_key, provider_conversation_id",
        "SELECT session_id || ':' || COUNT(*) FROM chat_blind_index GROUP BY session_id ORDER BY session_id",
        "SELECT snapshot_id || '|' || hex(encrypted_snapshot_blob) FROM chat_fts_snapshots ORDER BY snapshot_id",
        "SELECT provider || '|' || account_key || '|' || COALESCE(email, '-') FROM chat_accounts \
         ORDER BY provider, account_key",
    ] {
        out.extend(strings(database, sql).await);
        out.push("--".to_string());
    }
    out
}

/// Spec §9 test 11 (store side): one conversation of one account under two
/// profile-keyed sessions (one captured, one scraped) is merged on open by
/// the precedence of §6.3; its blind-index and FTS snapshot rows are cleaned,
/// the alias resolves, and a second open changes nothing. Rows of two
/// account keys are never merged, and the conversation is counted in
/// `conflictingAccountGroups` (HBR8: by account key).
#[tokio::test]
async fn test_sync_state_merges_profile_keyed_duplicates() {
    let mut log = TestLog::new("test_sync_state_merges_profile_keyed_duplicates");
    let db = TestDb::new();
    let captured_a = "chatgpt:profile-a:conv-dup";
    let scraped_b = "chatgpt:profile-b:conv-dup";
    write_store_with_duplicates(
        &db,
        &[
            // The captured copy wins although the scraped one is newer
            // (rule 2 before rule 3).
            Fixture {
                session_id: captured_a,
                profile: "profile-a",
                conversation: "conv-dup",
                account: (AVERY_KEY, AVERY),
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: true,
                body: "captured answer about lighthouses",
            },
            Fixture {
                session_id: scraped_b,
                profile: "profile-b",
                conversation: "conv-dup",
                account: (AVERY_KEY, AVERY),
                updated_at: "2026-10-02T10:00:00.000Z",
                captured: false,
                body: "scraped answer about harbours",
            },
            // Two accounts, one email label: never merged.
            Fixture {
                session_id: "chatgpt:profile-c:conv-two",
                profile: "profile-c",
                conversation: "conv-two",
                account: (AVERY_KEY, AVERY),
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: true,
                body: "avery answer",
            },
            Fixture {
                session_id: "chatgpt:profile-d:conv-two",
                profile: "profile-d",
                conversation: "conv-two",
                account: (BLAKE_KEY, BLAKE),
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: true,
                body: "blake answer",
            },
        ],
    )
    .await;
    let database = db.database().await;
    let winner_tokens = count(
        &database,
        &format!("SELECT COUNT(*) FROM chat_blind_index WHERE session_id = '{captured_a}'"),
    )
    .await;
    assert!(winner_tokens > 0);
    assert!(
        count(
            &database,
            &format!("SELECT COUNT(*) FROM chat_blind_index WHERE session_id = '{scraped_b}'"),
        )
        .await
            > 0
    );
    assert_eq!(
        count(&database, "SELECT COUNT(*) FROM chat_fts_snapshots").await,
        1
    );
    drop(database);

    // --- The next open: the merge.
    let (database, store) = db.open().await;
    let report = store.open_report().clone();
    log.record(format!("first open: {report:?}"));
    assert_eq!(report.merged_duplicates["chatgpt"].groups_merged, 1);
    assert_eq!(report.merged_duplicates["chatgpt"].rows_removed, 1);
    assert_eq!(report.conflicting_account_groups, 1);
    assert_eq!(
        strings(
            &database,
            "SELECT session_id FROM chat_sessions WHERE provider_conversation_id = 'conv-dup'"
        )
        .await,
        [captured_a]
    );
    assert_eq!(
        count(
            &database,
            &format!("SELECT COUNT(*) FROM chat_blind_index WHERE session_id = '{scraped_b}'")
        )
        .await,
        0,
        "the loser's blind-index rows are removed"
    );
    assert_eq!(
        count(
            &database,
            &format!("SELECT COUNT(*) FROM chat_blind_index WHERE session_id = '{captured_a}'")
        )
        .await,
        winner_tokens,
        "the winner's blind-index rows are untouched"
    );
    assert_eq!(
        count(&database, "SELECT COUNT(*) FROM chat_fts_snapshots").await,
        0,
        "the FTS snapshot may name the loser"
    );
    assert_eq!(
        strings(
            &database,
            "SELECT old_session_id || '>' || session_id FROM chat_session_aliases"
        )
        .await,
        [format!("{scraped_b}>{captured_a}")]
    );
    let resolved = store.get_session(scraped_b).await.expect("get").expect("the alias resolves");
    assert_eq!(resolved.session_id, captured_a);
    assert!(resolved.payload.turns[1].content.contains("lighthouses"));
    assert_eq!(resolved.account_key.as_deref(), Some(AVERY_KEY));
    assert_eq!(
        strings(
            &database,
            "SELECT account_key || '|' || body_state || '|' || session_id FROM chat_sync_conversations \
             WHERE provider_conversation_id = 'conv-dup'"
        )
        .await,
        [format!("{AVERY_KEY}|fetched|{captured_a}")],
        "one sync row, seeded from the captured winner under its account"
    );
    // The conversation under two accounts: two rows, two keys.
    assert_eq!(
        strings(
            &database,
            "SELECT account_key || '|' || body_state FROM chat_sync_conversations \
             WHERE provider_conversation_id = 'conv-two' ORDER BY account_key"
        )
        .await,
        [
            format!("{AVERY_KEY}|fetched"),
            format!("{BLAKE_KEY}|fetched")
        ]
    );
    assert_eq!(
        count(
            &database,
            "SELECT COUNT(*) FROM chat_sessions WHERE provider_conversation_id = 'conv-two'"
        )
        .await,
        2
    );
    let conflicts = store.conflicting_account_conversations().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].provider_conversation_id, "conv-two");
    // An FTS snapshot saved now must survive the next open.
    store.save_fts_snapshot("latest").await.expect("save the FTS snapshot");
    let before = snapshot(&database).await;
    drop(store);
    drop(database);

    // --- Second open: nothing to do, nothing changed.
    let (database, store) = db.open().await;
    let report = store.open_report().clone();
    log.record(format!("second open: {report:?}"));
    assert!(report.merged_duplicates.is_empty(), "{report:?}");
    assert_eq!(report.seeded, 0);
    assert_eq!(report.conflicting_account_groups, 1);
    assert_eq!(
        snapshot(&database).await,
        before,
        "a second open changes nothing"
    );
}

/// The six §7.1 columns of `chat_backfill_cursors`, in the order added.
const STATUS_COLUMNS: [&str; 6] = [
    "last_outcome_at",
    "last_reason",
    "last_timeout_secs",
    "last_error_detail",
    "last_success_at",
    "last_account_key",
];

async fn cursor_columns(database: &Database) -> Vec<String> {
    strings(
        database,
        "SELECT name FROM pragma_table_info('chat_backfill_cursors') ORDER BY cid",
    )
    .await
}

/// HBR7 and HBR8 (`specs/Chat-History-Sync-State.md` §7.1, §6.1): a store
/// whose `chat_backfill_cursors` is the HBR6 table gains the six status
/// columns on open, by `ALTER TABLE` guards, `last_account_key` last (HBR8,
/// in place of `last_account_email`); a second open changes nothing; an
/// outcome written before them is no recorded outcome (HBR8 removed the
/// legacy mapping); and the HBR6 schema code (verbatim copies of its cursor
/// queries, the tree at `6e0365aaaf`) still reads and writes the migrated
/// table.
///
/// The HBR6 table is made by dropping the six columns from a table this
/// release created (SQLite `ALTER TABLE … DROP COLUMN`), which leaves exactly
/// the HBR6 column list, checked below.
#[tokio::test]
async fn test_backfill_cursor_status_columns_added_and_old_release_opens() {
    let mut log = TestLog::new("test_backfill_cursor_status_columns_added_and_old_release_opens");
    let db = TestDb::new();
    let (database, store) = db.open().await;
    drop(store);
    for column in STATUS_COLUMNS {
        sqlx::query(&format!(
            "ALTER TABLE chat_backfill_cursors DROP COLUMN {column}"
        ))
        .execute(database.pool())
        .await
        .expect("drop a status column");
    }
    let hbr6_columns = cursor_columns(&database).await;
    assert_eq!(
        hbr6_columns,
        [
            "provider",
            "profile_name",
            "high_watermark_conv_id",
            "oldest_backfilled_conv_id",
            "backfill_complete",
            "total_synced_conversations",
            "consecutive_failures",
            "last_error",
            "last_sync_started_at",
            "last_sync_completed_at",
            "next_eligible_sync_at",
            "throttled_until",
            "last_outcome",
            "deferred_count",
        ]
    );
    // An HBR6 sweep's outcome (its `record_backfill_sweep_outcome`, verbatim),
    // over a pre-HBR6 cursor row.
    sqlx::query(
        "INSERT INTO chat_backfill_cursors (provider, profile_name, backfill_complete, \
         consecutive_failures, last_error, last_sync_started_at) \
         VALUES ('chatgpt', 'profile-3', 1, 1, 'invented old error', '2026-10-10T08:00:00Z')",
    )
    .execute(database.pool())
    .await
    .expect("write a pre-HBR6 cursor");
    let hbr6_record = r#"
            INSERT INTO chat_backfill_cursors (
                provider, profile_name, throttled_until, last_outcome, deferred_count
            ) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(provider, profile_name) DO UPDATE SET
                throttled_until = excluded.throttled_until,
                last_outcome    = excluded.last_outcome,
                deferred_count  = excluded.deferred_count
            "#;
    sqlx::query(hbr6_record)
        .bind("chatgpt")
        .bind("profile-3")
        .bind(None::<String>)
        .bind("not-authenticated")
        .bind(0i64)
        .execute(database.pool())
        .await
        .expect("write an HBR6 outcome");
    database.pool().close().await;

    // Open: the six columns are added, after the HBR6 ones.
    let (database, store) = db.open().await;
    let migrated = cursor_columns(&database).await;
    assert_eq!(migrated[..hbr6_columns.len()], hbr6_columns[..]);
    assert_eq!(migrated[hbr6_columns.len()..], STATUS_COLUMNS);
    let statuses = store.list_backfill_profile_statuses().await.expect("statuses");
    assert_eq!(statuses.len(), 1);
    let unrecorded = &statuses[0];
    assert_eq!(unrecorded.last_outcome_at, None);
    assert_eq!(
        unrecorded.last_outcome.as_deref(),
        Some("not-authenticated")
    );
    assert_eq!(
        unrecorded.effective_reason(),
        None,
        "no legacy mapping (HBR8)"
    );
    assert_eq!(unrecorded.effective_outcome(), None);
    drop(store);
    database.pool().close().await;

    // A second open changes nothing.
    let (database, store) = db.open().await;
    assert_eq!(cursor_columns(&database).await, migrated);
    assert_eq!(
        store.list_backfill_profile_statuses().await.expect("statuses"),
        statuses
    );

    // An HBR7 `no-cookies` sweep: its reason is read, though `last_outcome`
    // (the window state) stays `not-authenticated`; a later sweep that
    // obtained no account id keeps the key recorded before.
    let at = chrono::DateTime::parse_from_rfc3339("2026-10-22T09:00:00Z")
        .expect("time")
        .with_timezone(&chrono::Utc);
    store
        .record_backfill_sweep_report(
            "chatgpt",
            "profile-3",
            &BackfillOutcomeRecord {
                outcome_at: at,
                reason: None,
                timeout_secs: None,
                error: None,
                account_key: Some(AVERY_KEY.to_string()),
            },
        )
        .await
        .expect("record an ok sweep");
    store
        .record_backfill_sweep_report(
            "chatgpt",
            "profile-3",
            &BackfillOutcomeRecord {
                outcome_at: at + chrono::Duration::minutes(5),
                reason: Some(SweepReason::NoCookies),
                timeout_secs: None,
                error: Some(format!("{}\nsecond line", "x".repeat(400))),
                account_key: None,
            },
        )
        .await
        .expect("record a no-cookies sweep");
    let now = &store.list_backfill_profile_statuses().await.expect("statuses")[0];
    assert_eq!(now.last_outcome.as_deref(), Some("not-authenticated"));
    assert_eq!(now.effective_reason(), Some(SweepReason::NoCookies));
    assert_eq!(now.last_success_at.as_deref(), Some("2026-10-22T09:00:00Z"));
    assert_eq!(now.last_account_key.as_deref(), Some(AVERY_KEY));
    assert_eq!(
        now.last_error_detail.as_deref().map(|d| d.chars().count()),
        Some(300)
    );
    drop(store);

    // The HBR6 code reads and writes the migrated table: its sweep-state and
    // cursor queries, verbatim.
    sqlx::query(hbr6_record)
        .bind("chatgpt")
        .bind("profile-3")
        .bind(Some("2026-10-22T10:00:00Z"))
        .bind("throttled")
        .bind(4i64)
        .execute(database.pool())
        .await
        .expect("the HBR6 outcome write");
    let row = sqlx::query(
        "SELECT throttled_until, last_outcome, deferred_count FROM chat_backfill_cursors \
             WHERE provider = ? AND profile_name = ?",
    )
    .bind("chatgpt")
    .bind("profile-3")
    .fetch_one(database.pool())
    .await
    .expect("the HBR6 sweep-state read");
    assert_eq!(
        row.try_get::<String, _>("last_outcome").expect("text"),
        "throttled"
    );
    assert_eq!(row.try_get::<i64, _>("deferred_count").expect("int"), 4);
    let cursors = sqlx::query(
        r#"
            SELECT provider, profile_name, high_watermark_conv_id, oldest_backfilled_conv_id,
                   backfill_complete, total_synced_conversations, consecutive_failures,
                   last_error, last_sync_started_at, last_sync_completed_at, next_eligible_sync_at
            FROM chat_backfill_cursors
            ORDER BY provider ASC, profile_name ASC
            "#,
    )
    .fetch_all(database.pool())
    .await
    .expect("the HBR6 cursor list");
    assert_eq!(cursors.len(), 1);
    assert_eq!(
        cursors[0].try_get::<String, _>("last_error").expect("text"),
        "invented old error"
    );
    log.record("status columns added idempotently; HBR6 queries read and write the table");
}
