// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HBR6 (`milestones/2026-10-18-History-Backfill-Robustness.milestones.org`):
//! the open-time schema change, duplicate merge and seeding of the
//! per-conversation sync state (`specs/Chat-History-Sync-State.md` §6).
//!
//! Every test runs the real `EncryptedChatHistoryStore` against a real SQLite
//! file in a temporary directory, closes it and opens it again, as the CLI
//! and the daemon do. There are no mocks.
//!
//! **Stores "written by the previous release".** The previous release's write
//! path no longer exists in this tree, and its on-disk effect is what the
//! merge must repair: two `chat_sessions` rows of one conversation under two
//! profile-keyed session ids, and no HBR6 table at all. The fixture writes
//! each session through today's `upsert_session` (so its sealed blobs, blind
//! index and columns are exactly what any release writes; the blobs' AEAD
//! data binds the session id, origin and provider, not the conversation id),
//! with a temporary conversation id so that the new write path does not
//! resolve it to the first row; it then sets the routing columns with SQL and
//! drops the HBR6 tables. The result is byte for byte the state a previous
//! release leaves. A row "re-created by an older binary" is made the same
//! way.
//!
//! **The previous release's schema code** (test 13) is a verbatim copy of the
//! pre-HBR6 `ensure_schema` statement list, of its upsert `INSERT` and of its
//! `get_session` query (the tree at `48f4291fc7`), run against a database this
//! release migrated.
//!
//! Fixtures use invented identities only (`avery.example@example.test`, …).

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_local_db::chat_history::{
    BackfillOutcomeRecord, ChatAeadCipher, ChatConversationPayload, ChatHistoryKeyHierarchy,
    ChatOrigin, ChatRole, ChatSourceCapture, ChatSurface, ChatTurn, EncryptedChatHistoryStore,
    KEY_LEN, SweepReason, SymmetricKey, UpsertChatSessionRequest, build_session_aad,
    decrypt_and_decompress_bytes,
};
use ah_local_db::{Database, PoolConfig};
use sqlx::Row;
use test_log::TestLog;

const AVERY: &str = "avery.example@example.test";
const BLAKE: &str = "blake.example@example.test";
const CASEY: &str = "casey.example@example.test";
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

    /// Open the store as the CLI does: the schema change, merge and seeding
    /// run in this call.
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
    email: Option<&'a str>,
    updated_at: &'a str,
    captured: bool,
    body: &'a str,
}

fn request(f: &Fixture<'_>, conversation: &str) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    if let Some(email) = f.email {
        extra_metadata.insert("account_email".to_string(), email.to_string());
    }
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
    }
}

/// Write `fixtures` as the previous release left them (see the module docs),
/// with an FTS snapshot naming every session.
async fn write_previous_release_store(db: &TestDb, fixtures: &[Fixture<'_>]) {
    {
        let (database, store) = db.open().await;
        for (i, f) in fixtures.iter().enumerate() {
            let staging = format!("staging-{i}");
            store
                .upsert_session(&request(f, &staging))
                .await
                .expect("write a fixture session");
            sqlx::query(
                "UPDATE chat_sessions SET provider_conversation_id = ?, account_email = ? \
                 WHERE session_id = ?",
            )
            .bind(f.conversation)
            .bind(f.email)
            .bind(f.session_id)
            .execute(database.pool())
            .await
            .expect("set the fixture's routing columns");
        }
        store.save_fts_snapshot("latest").await.expect("save an FTS snapshot");
        drop_sync_tables(&database).await;
    }
}

/// The HBR6 tables, as a previous release's database does not have them.
async fn drop_sync_tables(database: &Database) {
    for table in [
        "chat_sync_listings",
        "chat_sync_conversations",
        "chat_sync_accounts",
        "chat_sync_account_throttle",
        "chat_session_aliases",
    ] {
        sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(database.pool())
            .await
            .expect("drop an HBR6 table");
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
        "SELECT session_id || '|' || COALESCE(account_email, '-') || '|' || provider_conversation_id \
         || '|' || hex(content_hash) || '|' || COALESCE(hex(encrypted_source_blob), '-') \
         FROM chat_sessions ORDER BY session_id",
        "SELECT old_session_id || '>' || session_id || '@' || merged_at FROM chat_session_aliases \
         ORDER BY old_session_id",
        "SELECT provider || '|' || account_key || '|' || provider_conversation_id || '|' || body_state \
         || '|' || COALESCE(session_id, '-') || '|' || COALESCE(fetched_remote_updated_at, '-') \
         FROM chat_sync_conversations ORDER BY provider, account_key, provider_conversation_id",
        "SELECT session_id || ':' || COUNT(*) FROM chat_blind_index GROUP BY session_id ORDER BY session_id",
        "SELECT snapshot_id || '|' || hex(encrypted_snapshot_blob) FROM chat_fts_snapshots ORDER BY snapshot_id",
    ] {
        out.extend(strings(database, sql).await);
        out.push("--".to_string());
    }
    out
}

/// Spec §9 test 11 (store side): one conversation under two profile-keyed
/// sessions (one captured, one scraped) is merged on open by the precedence
/// of §6.3; its blind-index and FTS snapshot rows are cleaned, the alias
/// resolves, and a second open changes nothing. Rows of two account emails
/// are never merged, and an email-less third row of that group is merged
/// with neither and counted. A row re-created under a merged-away id is
/// merged again on the next open, and no alias names an existing row.
#[tokio::test]
async fn test_sync_state_merges_profile_keyed_duplicates() {
    let mut log = TestLog::new("test_sync_state_merges_profile_keyed_duplicates");
    let db = TestDb::new();
    let captured_a = "chatgpt:profile-a:conv-dup";
    let scraped_b = "chatgpt:profile-b:conv-dup";
    write_previous_release_store(
        &db,
        &[
            // The captured copy wins although the scraped one is newer
            // (rule 2 before rule 3); its missing email is filled from the loser.
            Fixture {
                session_id: captured_a,
                profile: "profile-a",
                conversation: "conv-dup",
                email: None,
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: true,
                body: "captured answer about lighthouses",
            },
            Fixture {
                session_id: scraped_b,
                profile: "profile-b",
                conversation: "conv-dup",
                email: Some(AVERY),
                updated_at: "2026-10-02T10:00:00.000Z",
                captured: false,
                body: "scraped answer about harbours",
            },
            // Two accounts: never merged; the email-less row stays apart.
            Fixture {
                session_id: "chatgpt:profile-c:conv-two",
                profile: "profile-c",
                conversation: "conv-two",
                email: Some(BLAKE),
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: true,
                body: "blake answer",
            },
            Fixture {
                session_id: "chatgpt:profile-d:conv-two",
                profile: "profile-d",
                conversation: "conv-two",
                email: Some(CASEY),
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: true,
                body: "casey answer",
            },
            Fixture {
                session_id: "chatgpt:profile-e:conv-two",
                profile: "profile-e",
                conversation: "conv-two",
                email: None,
                updated_at: "2026-10-01T10:00:00.000Z",
                captured: false,
                body: "unknown account answer",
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

    // --- First open with HBR6: the merge.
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
        strings(
            &database,
            &format!("SELECT account_email FROM chat_sessions WHERE session_id = '{captured_a}'")
        )
        .await,
        [AVERY],
        "the winner's missing email is filled from the loser"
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
    assert_eq!(
        strings(
            &database,
            "SELECT account_key || '|' || body_state || '|' || session_id FROM chat_sync_conversations \
             WHERE provider_conversation_id = 'conv-dup'"
        )
        .await,
        [format!("email:{AVERY}|fetched|{captured_a}")],
        "one sync row, seeded from the captured winner"
    );
    // The conflicting group: three rows, three accounts (one unknown).
    assert_eq!(
        strings(
            &database,
            "SELECT account_key || '|' || body_state FROM chat_sync_conversations \
             WHERE provider_conversation_id = 'conv-two' ORDER BY account_key"
        )
        .await,
        [
            "|stale".to_string(),
            format!("email:{BLAKE}|fetched"),
            format!("email:{CASEY}|fetched")
        ]
    );
    assert_eq!(
        count(
            &database,
            "SELECT COUNT(*) FROM chat_sessions WHERE provider_conversation_id = 'conv-two'"
        )
        .await,
        3
    );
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
    drop(store);

    // --- An older binary re-creates the merged-away id (it looks the session
    // up by profile and id, finds neither, and inserts it), newer and
    // captured this time, without a sync row.
    sqlx::query("DELETE FROM chat_session_aliases")
        .execute(database.pool())
        .await
        .unwrap();
    {
        let store = EncryptedChatHistoryStore::open_with_master_key(
            database.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .unwrap();
        let recreated = Fixture {
            session_id: scraped_b,
            profile: "profile-b",
            conversation: "conv-dup",
            email: Some(AVERY),
            updated_at: "2026-10-05T10:00:00.000Z",
            captured: true,
            body: "re-created answer about breakwaters",
        };
        store.upsert_session(&request(&recreated, "staging-recreated")).await.unwrap();
    }
    sqlx::query(
        "UPDATE chat_sessions SET provider_conversation_id = 'conv-dup' WHERE session_id = ?",
    )
    .bind(scraped_b)
    .execute(database.pool())
    .await
    .unwrap();
    sqlx::query(
        "DELETE FROM chat_sync_conversations WHERE provider_conversation_id = 'staging-recreated'",
    )
    .execute(database.pool())
    .await
    .unwrap();
    // The alias the merge wrote is back, as the older binary leaves it.
    sqlx::query(
        "INSERT INTO chat_session_aliases (old_session_id, session_id, merged_at) VALUES (?, ?, ?)",
    )
    .bind(scraped_b)
    .bind(captured_a)
    .bind("2026-10-21T00:00:00.000Z")
    .execute(database.pool())
    .await
    .unwrap();
    drop(database);

    let (database, store) = db.open().await;
    log.record(format!("third open: {:?}", store.open_report()));
    assert_eq!(
        store.open_report().merged_duplicates["chatgpt"].rows_removed,
        1
    );
    assert_eq!(
        strings(
            &database,
            "SELECT session_id FROM chat_sessions WHERE provider_conversation_id = 'conv-dup'"
        )
        .await,
        [scraped_b],
        "the re-created row is newer and captured: it wins"
    );
    assert_eq!(
        strings(
            &database,
            "SELECT old_session_id || '>' || session_id FROM chat_session_aliases"
        )
        .await,
        [format!("{captured_a}>{scraped_b}")],
        "the shadowing alias is gone and the former winner is aliased"
    );
    assert_eq!(
        count(
            &database,
            "SELECT COUNT(*) FROM chat_session_aliases a JOIN chat_sessions s ON s.session_id = a.old_session_id"
        )
        .await,
        0,
        "no alias names an existing row"
    );
    assert_eq!(
        strings(
            &database,
            "SELECT body_state || '|' || session_id FROM chat_sync_conversations WHERE provider_conversation_id = 'conv-dup'"
        )
        .await,
        [format!("fetched|{scraped_b}")]
    );
    let resolved = store.get_session(captured_a).await.unwrap().expect("old winner id resolves");
    assert_eq!(resolved.session_id, scraped_b);
    assert!(resolved.payload.turns[1].content.contains("breakwaters"));
}

/// The pre-HBR6 `ensure_schema` statement list (verbatim, see the module docs).
const PREVIOUS_RELEASE_SCHEMA: [&str; 9] = [
    r#"
    CREATE TABLE IF NOT EXISTS chat_history_meta (
        key         TEXT PRIMARY KEY NOT NULL,
        value_blob  BLOB NOT NULL,
        updated_at  TEXT NOT NULL
    )
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_sessions (
        session_id               TEXT PRIMARY KEY NOT NULL,
        session_kind             TEXT NOT NULL DEFAULT 'chat',
        provider                 TEXT NOT NULL,
        profile_name             TEXT NOT NULL DEFAULT 'default',
        account_email            TEXT,
        task_id                  TEXT,
        provider_conversation_id TEXT,
        origin_kind              TEXT NOT NULL,
        surface                  TEXT NOT NULL,
        in_agent_shell           INTEGER NOT NULL DEFAULT 0,
        incognito                INTEGER NOT NULL DEFAULT 0,
        ahr_session_id           TEXT,
        ahr_path                 TEXT,
        turn_count               INTEGER NOT NULL DEFAULT 0,
        uncompressed_bytes       INTEGER NOT NULL DEFAULT 0,
        compressed_bytes         INTEGER NOT NULL DEFAULT 0,
        aead_alg                 TEXT NOT NULL DEFAULT 'aes-256-gcm',
        schema_version           INTEGER NOT NULL DEFAULT 1,
        created_at               TEXT NOT NULL,
        updated_at               TEXT NOT NULL,
        last_synced_at           TEXT,
        content_hash             BLOB NOT NULL,
        encrypted_summary_blob   BLOB NOT NULL,
        encrypted_payload_blob   BLOB NOT NULL
    )
    "#,
    r#"
    CREATE UNIQUE INDEX IF NOT EXISTS idx_chat_sessions_provider_conv
        ON chat_sessions (provider, profile_name, provider_conversation_id)
        WHERE provider_conversation_id IS NOT NULL
    "#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_chat_sessions_origin_updated
        ON chat_sessions (origin_kind, updated_at DESC)
    "#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_chat_sessions_provider_updated
        ON chat_sessions (provider, profile_name, updated_at DESC)
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_blind_index (
        token_hmac   BLOB NOT NULL,
        token_kind   INTEGER NOT NULL,
        session_id   TEXT NOT NULL,
        PRIMARY KEY (token_hmac, token_kind, session_id)
    )
    "#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_chat_blind_index_session
        ON chat_blind_index (session_id)
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_fts_snapshots (
        snapshot_id              TEXT PRIMARY KEY NOT NULL,
        covered_up_to_updated_at TEXT NOT NULL,
        session_count            INTEGER NOT NULL,
        encrypted_snapshot_blob  BLOB NOT NULL,
        created_at               TEXT NOT NULL
    )
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS chat_backfill_cursors (
        provider                      TEXT NOT NULL,
        profile_name                  TEXT NOT NULL,
        high_watermark_conv_id        TEXT,
        oldest_backfilled_conv_id     TEXT,
        backfill_complete             INTEGER NOT NULL DEFAULT 0,
        total_synced_conversations    INTEGER NOT NULL DEFAULT 0,
        consecutive_failures          INTEGER NOT NULL DEFAULT 0,
        last_error                    TEXT,
        last_sync_started_at          TEXT,
        last_sync_completed_at        TEXT,
        next_eligible_sync_at         TEXT,
        PRIMARY KEY (provider, profile_name)
    )
    "#,
];

/// The pre-HBR6 idempotent migration guards (verbatim).
const PREVIOUS_RELEASE_ALTERS: [&str; 10] = [
    "ALTER TABLE chat_sessions ADD COLUMN session_kind TEXT NOT NULL DEFAULT 'chat'",
    "ALTER TABLE chat_sessions ADD COLUMN account_email TEXT",
    "ALTER TABLE chat_sessions ADD COLUMN task_id TEXT",
    "ALTER TABLE chat_sessions ADD COLUMN encrypted_source_blob BLOB",
    "ALTER TABLE chat_sessions ADD COLUMN source_uncompressed_bytes INTEGER",
    "ALTER TABLE chat_sessions ADD COLUMN source_compressed_bytes INTEGER",
    "CREATE INDEX IF NOT EXISTS idx_chat_sessions_kind_updated ON chat_sessions (session_kind, updated_at DESC)",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN throttled_until TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_outcome TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN deferred_count INTEGER NOT NULL DEFAULT 0",
];

/// The pre-HBR6 `get_session` query (verbatim).
const PREVIOUS_RELEASE_GET_SESSION: &str = r#"
    SELECT session_id, session_kind, provider, profile_name, account_email, task_id,
           provider_conversation_id, origin_kind, surface, in_agent_shell, incognito,
           ahr_session_id, ahr_path, turn_count,
           uncompressed_bytes, compressed_bytes, aead_alg, schema_version,
           created_at, updated_at,
           encrypted_summary_blob, encrypted_payload_blob
    FROM chat_sessions
    WHERE session_id = ?
"#;

/// The pre-HBR6 upsert's lookup and `INSERT … ON CONFLICT` (verbatim).
const PREVIOUS_RELEASE_LOOKUP: &str = "SELECT session_id, origin_kind, surface, in_agent_shell, incognito, ahr_session_id, ahr_path \
     FROM chat_sessions \
     WHERE (provider = ? AND profile_name = ? AND provider_conversation_id = ?) OR session_id = ? \
     LIMIT 1";

/// Spec §9 test 13: a database migrated by this release still opens with the
/// previous release's schema code (the change adds tables only), which reads
/// its sessions and writes new ones; the next HBR6 open seeds what it wrote.
#[tokio::test]
async fn test_sync_state_database_opens_with_previous_release() {
    let mut log = TestLog::new("test_sync_state_database_opens_with_previous_release");
    let db = TestDb::new();
    write_previous_release_store(
        &db,
        &[Fixture {
            session_id: "chatgpt:profile-a:conv-old",
            profile: "profile-a",
            conversation: "conv-old",
            email: Some(AVERY),
            updated_at: "2026-10-01T10:00:00.000Z",
            captured: true,
            body: "an answer the previous release stored",
        }],
    )
    .await;
    // Migrated by this release.
    {
        let (database, store) = db.open().await;
        log.record(format!("migrated: {:?}", store.open_report()));
        assert_eq!(
            count(&database, "SELECT COUNT(*) FROM chat_sync_conversations").await,
            1
        );
    }

    // --- The previous release opens it.
    let database = db.database().await;
    let pool = database.pool();
    for stmt in PREVIOUS_RELEASE_SCHEMA {
        sqlx::query(stmt).execute(pool).await.expect("the previous release's DDL runs");
    }
    for alter in PREVIOUS_RELEASE_ALTERS {
        // Its guards ignore "duplicate column", as the previous release does.
        let _ = sqlx::query(alter).execute(pool).await;
    }
    let salt: Vec<u8> =
        sqlx::query("SELECT value_blob FROM chat_history_meta WHERE key = 'db_salt'")
            .fetch_one(pool)
            .await
            .unwrap()
            .try_get("value_blob")
            .unwrap();
    let mut db_salt = [0u8; KEY_LEN];
    db_salt.copy_from_slice(&salt);
    let keys = ChatHistoryKeyHierarchy::from_master_key(SymmetricKey::from_bytes(KEY), db_salt);
    let row = sqlx::query(PREVIOUS_RELEASE_GET_SESSION)
        .bind("chatgpt:profile-a:conv-old")
        .fetch_one(pool)
        .await
        .expect("the previous release's query finds the session");
    let session_id: String = row.try_get("session_id").unwrap();
    let origin_kind: String = row.try_get("origin_kind").unwrap();
    let provider: String = row.try_get("provider").unwrap();
    let payload: Vec<u8> = row.try_get("encrypted_payload_blob").unwrap();
    let plain = decrypt_and_decompress_bytes(
        &keys.conversation_dek(&session_id),
        &payload,
        &build_session_aad("payload", &session_id, &origin_kind, &provider, 1),
    )
    .expect("the previous release decrypts the session");
    let payload: ChatConversationPayload = serde_json::from_slice(&plain).unwrap();
    assert!(payload.turns[1].content.contains("previous release stored"));

    // It writes a new conversation the way it always did (lookup by
    // profile, then an INSERT); nothing in the added tables gets in the way.
    let found = sqlx::query(PREVIOUS_RELEASE_LOOKUP)
        .bind("chatgpt")
        .bind("profile-a")
        .bind("conv-new")
        .bind("chatgpt:profile-a:conv-new")
        .fetch_optional(pool)
        .await
        .unwrap();
    assert!(found.is_none());
    sqlx::query(
        "INSERT INTO chat_sessions (session_id, session_kind, provider, profile_name, account_email, \
         provider_conversation_id, origin_kind, surface, created_at, updated_at, content_hash, \
         encrypted_summary_blob, encrypted_payload_blob) \
         SELECT 'chatgpt:profile-a:conv-new', session_kind, provider, profile_name, account_email, \
         'conv-new', origin_kind, surface, created_at, updated_at, content_hash, \
         encrypted_summary_blob, encrypted_payload_blob FROM chat_sessions \
         WHERE session_id = 'chatgpt:profile-a:conv-old'",
    )
    .execute(pool)
    .await
    .expect("the previous release inserts a session");
    drop(database);

    // --- The next HBR6 open seeds the row the previous release wrote.
    let (database, store) = db.open().await;
    log.record(format!("reopened: {:?}", store.open_report()));
    assert_eq!(store.open_report().seeded, 1);
    assert_eq!(
        strings(
            &database,
            "SELECT provider_conversation_id || '|' || body_state FROM chat_sync_conversations \
             ORDER BY provider_conversation_id"
        )
        .await,
        ["conv-new|stale", "conv-old|fetched"],
        "the copied row has no source capture: it is seeded stale"
    );
}

/// The six §7.1 columns of `chat_backfill_cursors`, in the order added.
const STATUS_COLUMNS: [&str; 6] = [
    "last_outcome_at",
    "last_reason",
    "last_timeout_secs",
    "last_error_detail",
    "last_success_at",
    "last_account_email",
];

async fn cursor_columns(database: &Database) -> Vec<String> {
    strings(
        database,
        "SELECT name FROM pragma_table_info('chat_backfill_cursors') ORDER BY cid",
    )
    .await
}

/// HBR7 (`specs/Chat-History-Sync-State.md` §7.1, §6.1): a store whose
/// `chat_backfill_cursors` is the HBR6 table gains the six status columns on
/// open, by `ALTER TABLE` guards; a second open changes nothing; an outcome
/// written before them reads with the legacy mapping; and the HBR6 schema
/// code (verbatim copies of its cursor queries, the tree at `6e0365aaaf`)
/// still reads and writes the migrated table.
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
    let legacy = &statuses[0];
    assert_eq!(legacy.last_outcome_at, None);
    assert_eq!(legacy.effective_reason(), Some(SweepReason::SignedOut));
    assert_eq!(legacy.effective_outcome(), Some("not-authenticated"));
    assert!(legacy.has_legacy_values());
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
    // resolved no email keeps the one recorded before.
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
                account_email: Some(AVERY.to_string()),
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
                account_email: None,
            },
        )
        .await
        .expect("record a no-cookies sweep");
    let now = &store.list_backfill_profile_statuses().await.expect("statuses")[0];
    assert_eq!(now.last_outcome.as_deref(), Some("not-authenticated"));
    assert_eq!(now.effective_reason(), Some(SweepReason::NoCookies));
    assert_eq!(now.last_success_at.as_deref(), Some("2026-10-22T09:00:00Z"));
    assert_eq!(now.last_account_email.as_deref(), Some(AVERY));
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

// ===========================================================================
// HBR7: the automatic re-key of an email change (§4.1.2)
// ===========================================================================

/// Every table of the store, every row, every column (`quote()`d, blobs as
/// hex), for "the store is byte-identical".
async fn full_dump(database: &Database) -> Vec<String> {
    let tables = strings(
        database,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .await;
    let mut out = Vec::new();
    for table in tables {
        let columns = strings(
            database,
            &format!("SELECT name FROM pragma_table_info('{table}')"),
        )
        .await;
        let row = columns
            .iter()
            .map(|c| format!("quote(\"{c}\")"))
            .collect::<Vec<_>>()
            .join(" || '|' || ");
        out.push(format!("== {table}"));
        out.extend(
            strings(
                database,
                &format!("SELECT {row} AS r FROM {table} ORDER BY r"),
            )
            .await,
        );
    }
    out
}

fn envelope(id: &str) -> ah_local_db::chat_history::EnvelopeInput {
    ah_local_db::chat_history::EnvelopeInput {
        id: id.to_string(),
        title: Some(format!("Invented {id}")),
        model: None,
        created_at: Some("2026-09-01T08:00:00.000Z".to_string()),
        updated_at: Some("2026-09-02T08:00:00.000Z".to_string()),
        archived: false,
        account_context: "default".to_string(),
        context_rank: 0,
    }
}

/// HBR7, `specs/Chat-History-Sync-State.md` §4.1.2 at the store: re-keying
/// (`chatgpt`, `email:O`) to `email:N` moves every chat session (the column;
/// the sealed payload opens with `account_email` N and its `content_hash` is
/// recomputed; session id, blind-index rows, `updated_at` and source capture
/// unchanged), every sync row (the envelope opens under N's key and AAD; body
/// state and times kept), its listing, account, throttle and
/// `last_account_email` rows, and writes one `chat_account_rekeys` row. An
/// envelope that does not open becomes NULL. A payload that does not open
/// fails the re-key and leaves the store byte-identical. Conditions that
/// change between the check and the lock (a second user id recorded; another
/// re-key committed) make it write nothing.
#[tokio::test]
async fn test_account_rekey_moves_every_row_in_one_transaction() {
    use ah_local_db::chat_history::{
        AccountEmailChange, AccountRekeyRequest, AccountRekeyResult, BackfillSweepState,
        EnvelopePage, RekeyAmbiguity, hmac_sha256,
    };
    let mut log = TestLog::new("test_account_rekey_moves_every_row_in_one_transaction");
    const OLD: &str = AVERY;
    const NEW: &str = "avery.renamed@example.org";
    const USER: &str = "user-invented-avery";
    let old_key = format!("email:{OLD}");
    let new_key = format!("email:{NEW}");
    let db = TestDb::new();
    let (database, store) = db.open().await;

    // A listing of three conversations under O through profile-a, with the
    // user id recorded; two of them read (one captured), the third only listed.
    let items = [
        envelope("conv-r1"),
        envelope("conv-r2"),
        envelope("conv-r3"),
    ];
    let listed_at = chrono::Utc::now();
    store
        .apply_envelope_page(&EnvelopePage {
            provider: "chatgpt",
            account_key: &old_key,
            profile_name: "profile-a",
            account_email: Some(OLD),
            items: &items,
            listed_at,
        })
        .await
        .expect("commit a listing page");
    store
        .record_sync_listing_started("chatgpt", &old_key, "default", listed_at, Some(USER))
        .await
        .expect("record the user id");
    for (id, captured) in [("conv-r1", true), ("conv-r2", false)] {
        let fixture = Fixture {
            session_id: &format!("chatgpt:profile-a:{id}"),
            profile: "profile-a",
            conversation: id,
            email: Some(OLD),
            updated_at: "2026-09-02T08:00:00.000Z",
            captured,
            body: "an invented answer",
        };
        store.upsert_session(&request(&fixture, id)).await.expect("write a session");
    }
    store
        .record_account_throttle(
            "chatgpt",
            &old_key,
            &BackfillSweepState {
                throttled_until: Some("2026-09-03T08:00:00Z".to_string()),
                last_outcome: Some("throttled".to_string()),
                deferred_count: 3,
            },
            listed_at,
        )
        .await
        .expect("record a throttle");
    store
        .record_backfill_sweep_report(
            "chatgpt",
            "profile-a",
            &BackfillOutcomeRecord {
                outcome_at: listed_at,
                reason: None,
                timeout_secs: None,
                error: None,
                account_email: Some(OLD.to_string()),
            },
        )
        .await
        .expect("record the profile's outcome");
    // The third row's envelope does not open (it is replaced by garbage).
    sqlx::query(
        "UPDATE chat_sync_conversations SET encrypted_envelope_blob = X'00010203' \
         WHERE provider_conversation_id = 'conv-r3'",
    )
    .execute(database.pool())
    .await
    .expect("spoil an envelope");

    let unchanged = |sql: &'static str| {
        let database = &database;
        async move { strings(database, sql).await }
    };
    let kept_sql = "SELECT session_id || '|' || updated_at || '|' || COALESCE(hex(encrypted_source_blob), '-') \
                    || '|' || hex(encrypted_summary_blob) || '|' || aead_alg || '|' || schema_version \
                    FROM chat_sessions ORDER BY session_id";
    let index_sql = "SELECT session_id || '|' || hex(token_hmac) || '|' || token_kind FROM chat_blind_index \
                     ORDER BY session_id, token_hmac, token_kind";
    let rows_sql = "SELECT provider_conversation_id || '|' || body_state || '|' || COALESCE(first_listed_at, '-') \
                    || '|' || COALESCE(last_listed_at, '-') || '|' || COALESCE(fetched_at, '-') || '|' \
                    || COALESCE(fetched_remote_updated_at, '-') || '|' || COALESCE(session_id, '-') \
                    FROM chat_sync_conversations ORDER BY provider_conversation_id";
    let kept_before = unchanged(kept_sql).await;
    let index_before = unchanged(index_sql).await;
    let rows_before = unchanged(rows_sql).await;
    let hashes_before = strings(
        &database,
        "SELECT hex(content_hash) FROM chat_sessions ORDER BY session_id",
    )
    .await;

    assert_eq!(
        store.account_email_change("chatgpt", USER, &new_key).await.expect("check"),
        AccountEmailChange::Rekey {
            from_account_key: old_key.clone()
        }
    );
    let request = AccountRekeyRequest {
        provider: "chatgpt",
        provider_user_id: USER,
        new_email: NEW,
        profile_name: "profile-a",
        now: chrono::Utc::now(),
    };

    // 1. A payload that does not open fails the re-key; nothing changes.
    let good_payload = strings(
        &database,
        "SELECT hex(encrypted_payload_blob) FROM chat_sessions WHERE session_id = 'chatgpt:profile-a:conv-r2'",
    )
    .await;
    sqlx::query(
        "UPDATE chat_sessions SET encrypted_payload_blob = X'0001020304050607' \
         WHERE session_id = 'chatgpt:profile-a:conv-r2'",
    )
    .execute(database.pool())
    .await
    .expect("spoil a payload");
    let spoiled = full_dump(&database).await;
    assert!(
        store.rekey_account(&request).await.is_err(),
        "a payload that does not open fails the re-key"
    );
    assert_eq!(
        full_dump(&database).await,
        spoiled,
        "a failed re-key writes nothing"
    );
    sqlx::query(&format!(
        "UPDATE chat_sessions SET encrypted_payload_blob = X'{}' \
         WHERE session_id = 'chatgpt:profile-a:conv-r2'",
        good_payload[0]
    ))
    .execute(database.pool())
    .await
    .expect("restore the payload");

    // 2. A second user id recorded under O after the check: nothing is written.
    store
        .record_sync_listing_started(
            "chatgpt",
            &old_key,
            "workspace-2",
            listed_at,
            Some("user-invented-other"),
        )
        .await
        .expect("record a second user id");
    let before = full_dump(&database).await;
    assert_eq!(
        store.rekey_account(&request).await.expect("re-key"),
        AccountRekeyResult::Ambiguous(RekeyAmbiguity::OldKeyHasAnotherUserId {
            old_account_key: old_key.clone()
        })
    );
    assert_eq!(
        full_dump(&database).await,
        before,
        "an ambiguous re-key writes nothing"
    );
    sqlx::query("DELETE FROM chat_sync_accounts WHERE account_context = 'workspace-2'")
        .execute(database.pool())
        .await
        .expect("forget the second user id");

    // 3. The re-key.
    let outcome = match store.rekey_account(&request).await.expect("re-key") {
        AccountRekeyResult::Rekeyed(outcome) => outcome,
        other => panic!("expected a re-key, got {other:?}"),
    };
    log.record(format!("{outcome:?}"));
    assert_eq!(outcome.tied_profiles, vec!["profile-a".to_string()]);
    assert_eq!(
        (
            outcome.record.sessions_moved,
            outcome.record.conversations_moved,
            outcome.record.sessions_merged
        ),
        (2, 3, 0)
    );

    // Sessions: the column and the sealed payload say N; everything that
    // holds no email is unchanged.
    assert_eq!(
        strings(
            &database,
            "SELECT account_email FROM chat_sessions ORDER BY session_id"
        )
        .await,
        vec![NEW.to_string(), NEW.to_string()]
    );
    assert_eq!(unchanged(kept_sql).await, kept_before);
    assert_eq!(unchanged(index_sql).await, index_before);
    let hashes_after = strings(
        &database,
        "SELECT hex(content_hash) FROM chat_sessions ORDER BY session_id",
    )
    .await;
    for (id, (before, after)) in
        ["conv-r1", "conv-r2"].iter().zip(hashes_before.iter().zip(&hashes_after))
    {
        let session_id = format!("chatgpt:profile-a:{id}");
        let session = store
            .get_session(&session_id)
            .await
            .expect("read the session")
            .expect("the session exists");
        assert_eq!(session.account_email(), Some(NEW), "{id}: the sealed email");
        // The hash and size as `upsert_session` computes them.
        let json = serde_json::to_vec(&session.payload).expect("serialize");
        let expected = hmac_sha256(store.keys().payload_aead_key().as_bytes(), &json);
        let hex: String = expected.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(after, &hex, "{id}: content_hash recomputed");
        assert_ne!(before, after, "{id}: the payload changed");
        assert_eq!(
            session.uncompressed_bytes,
            json.len(),
            "{id}: uncompressed_bytes"
        );
    }

    // Sync rows: re-keyed with their state and times; envelopes open under N.
    assert_eq!(unchanged(rows_sql).await, rows_before);
    assert_eq!(
        strings(
            &database,
            "SELECT DISTINCT account_key FROM chat_sync_conversations"
        )
        .await,
        vec![new_key.clone()]
    );
    for id in ["conv-r1", "conv-r2"] {
        assert_eq!(
            store
                .sync_envelope_title("chatgpt", &new_key, id)
                .await
                .expect("open the envelope"),
            Some(format!("Invented {id}")),
            "{id}: the envelope opens under N's key and AAD"
        );
    }
    assert_eq!(
        count(
            &database,
            "SELECT COUNT(*) FROM chat_sync_conversations WHERE provider_conversation_id = 'conv-r3' \
             AND encrypted_envelope_blob IS NULL"
        )
        .await,
        1,
        "an envelope that does not open becomes NULL"
    );
    // Listing, account, throttle and profile-outcome rows.
    assert_eq!(
        strings(
            &database,
            "SELECT DISTINCT account_key FROM chat_sync_listings"
        )
        .await,
        vec![new_key.clone()]
    );
    assert_eq!(
        strings(
            &database,
            "SELECT account_key || '|' || provider_user_id FROM chat_sync_accounts"
        )
        .await,
        vec![format!("{new_key}|{USER}")]
    );
    assert_eq!(
        strings(
            &database,
            "SELECT account_key || '|' || throttled_until || '|' || deferred_count FROM chat_sync_account_throttle"
        )
        .await,
        vec![format!("{new_key}|2026-09-03T08:00:00Z|3")]
    );
    assert_eq!(
        strings(
            &database,
            "SELECT last_account_email FROM chat_backfill_cursors"
        )
        .await,
        vec![NEW.to_string()]
    );
    let records = store.list_account_rekeys().await.expect("list re-keys");
    assert_eq!(records, vec![outcome.record.clone()]);
    assert_eq!(records[0].from_email(), OLD);
    assert_eq!(records[0].to_email(), NEW);

    // 4. Another re-key committed first: the next one writes nothing.
    let after = full_dump(&database).await;
    assert_eq!(
        store.account_email_change("chatgpt", USER, &new_key).await.expect("check"),
        AccountEmailChange::Unchanged
    );
    assert_eq!(
        store.rekey_account(&request).await.expect("re-key again"),
        AccountRekeyResult::Unchanged
    );
    assert_eq!(
        full_dump(&database).await,
        after,
        "a second re-key changes nothing"
    );
    drop(store);

    // A reopen (the open-time merge and seeding) changes nothing either.
    let (database, _store) = db.open().await;
    assert_eq!(full_dump(&database).await, after);
    log.record("re-key moved every row in one transaction");
}
