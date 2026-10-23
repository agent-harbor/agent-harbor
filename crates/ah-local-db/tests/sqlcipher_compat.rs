// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: SQLCipher compatibility spike.
//!
//! Proves, on the platform the test runs on, that the SQLCipher engine this
//! workspace links (`libsqlite3-sys` `bundled-sqlcipher` with CommonCrypto on
//! macOS, `bundled-sqlcipher-vendored-openssl` on Linux and Windows) can carry
//! the encrypted history store planned for SDS3:
//!
//! - FTS5 with the `unicode61` and `trigram` tokenizers works on a keyed
//!   database, and `bm25()` honours per-column weights;
//! - no plaintext reaches the main file, the `-wal` file or the `-shm` file
//!   (with a negative control proving the scan finds plaintext when the
//!   database is unkeyed);
//! - `PRAGMA key` as the first statement works in SQLx's migration pool (the
//!   real daemon migration set is applied to a keyed file) and in a runtime
//!   `AnyPool`'s `after_connect`;
//! - unkeyed connections (the rusqlite connections of the cookie importer and
//!   the agent adapters, and plain SQLx pools) behave as plain SQLite;
//! - an existing plaintext database is converted with `sqlcipher_export`, the
//!   migration path SDS3 uses for `daemon.sqlite`;
//! - the key never reaches a log: every tracing event of keyed pools is
//!   captured and searched for the key, with a control pool that does log
//!   statements proving the capture would see it.
//!
//! No mocks: every test drives the real linked engine against real files in a
//! temporary directory. The one stand-in is the tracing subscriber of the
//! key-logging test, a capture layer, because the property under test is what
//! SQLx hands to whatever subscriber is installed. All fixture text is
//! invented. Keys are generated per test and never printed.
//!
//! Run with `just test-sqlcipher-compat` (all platforms; CI runs it on Linux,
//! macOS and Windows).

#[path = "support/test_log.rs"]
mod test_log;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ah_local_db::connection::{SQLITE_RUNTIME_CONNECTION_PRAGMAS, sqlite_url_from_path};
use ah_local_db::migrations::{SCHEMA_MIGRATIONS_TABLE, SQLITE_MIGRATOR, run_sqlite_migrations};
use ah_local_db::sqlcipher::{
    EXPECTED_CIPHER_PROVIDER, engine_identity, key_connection, keyed_any_connect_options,
    keyed_sqlite_connect_options,
};
use ah_vault_crypto::SymmetricKey;
use sqlx::any::{AnyConnectOptions, AnyPoolOptions, install_default_drivers};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::{ConnectOptions, Executor, Row};
use test_log::TestLog;
use tracing_subscriber::layer::SubscriberExt as _;

/// The first 16 bytes of every plaintext SQLite database file.
/// <https://www.sqlite.org/fileformat.html#the_database_header>
const SQLITE_PLAINTEXT_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Invented filler vocabulary for the FTS corpus around the sentinel.
const FILLER_WORDS: [&str; 16] = [
    "harbor", "lantern", "compass", "meadow", "copper", "willow", "granite", "orchard", "pebble",
    "thistle", "beacon", "saffron", "juniper", "quarry", "cobalt", "ember",
];

/// A unique, invented sentence that appears exactly once in the corpus.
struct Sentinel {
    /// The full sentence stored in the database.
    phrase: String,
    /// A unique word of the sentence: `unicode61` indexes it as one token, so
    /// an unencrypted word index stores these exact bytes.
    word: String,
    /// A substring spanning a word boundary, found only through `trigram`.
    substring: String,
}

impl Sentinel {
    fn new() -> Self {
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let word = format!("zephyrquill{}", &suffix[..12]);
        let phrase = format!("the {word} obsidian lighthouse keeper whistled");
        let substring = format!("{} obsidian ligh", &word[4..]);
        Self {
            phrase,
            word,
            substring,
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

/// What one file of a database looked like on disk at one point in time.
#[derive(Debug)]
struct FileScan {
    name: String,
    size: u64,
    has_phrase: bool,
    has_word: bool,
    has_plaintext_header: bool,
}

/// Scan the main file and its `-wal` and `-shm` companions for the sentinel.
fn scan_database_files(
    log: &mut TestLog,
    phase: &str,
    db: &Path,
    sentinel: &Sentinel,
) -> Vec<FileScan> {
    let mut scans = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{suffix}", db.display()));
        let Ok(bytes) = std::fs::read(&path) else {
            log.record(format!("{phase}: {} absent", path.display()));
            continue;
        };
        let scan = FileScan {
            name: format!("history.sqlite{suffix}"),
            size: bytes.len() as u64,
            has_phrase: contains(&bytes, sentinel.phrase.as_bytes()),
            has_word: contains(&bytes, sentinel.word.as_bytes()),
            has_plaintext_header: bytes.starts_with(SQLITE_PLAINTEXT_HEADER),
        };
        log.record(format!("{phase}: {scan:?}"));
        scans.push(scan);
    }
    scans
}

fn scan_of<'a>(scans: &'a [FileScan], name: &str) -> &'a FileScan {
    scans
        .iter()
        .find(|scan| scan.name == name)
        .unwrap_or_else(|| panic!("{name} was not present on disk"))
}

/// WAL-mode options with automatic checkpoints off, so the indexed pages stay
/// in the `-wal` file until the test checkpoints explicitly.
fn history_options(db: &Path, key: Option<&SymmetricKey>) -> SqliteConnectOptions {
    let options = SqliteConnectOptions::new()
        .filename(db)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(60))
        .pragma("wal_autocheckpoint", "0");
    match key {
        Some(key) => keyed_sqlite_connect_options(options, key).expect("key the options"),
        None => options.disable_statement_logging(),
    }
}

async fn single_connection_pool(options: SqliteConnectOptions) -> SqlitePool {
    SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("open SQLite pool")
}

/// Create the two FTS5 indexes SDS3 plans (words and substrings) as ordinary
/// FTS5 tables, so the indexed text also lives in their shadow tables.
async fn create_fts_schema(pool: &SqlitePool) {
    for statement in [
        "CREATE VIRTUAL TABLE turns_words USING fts5(title, body, tokenize = 'unicode61')",
        "CREATE VIRTUAL TABLE turns_trigram USING fts5(title, body, tokenize = 'trigram')",
    ] {
        pool.execute(statement).await.expect("create FTS5 table");
    }
}

async fn insert_turn(pool: &SqlitePool, rowid: i64, title: &str, body: &str) {
    for table in ["turns_words", "turns_trigram"] {
        sqlx::query(&format!(
            "INSERT INTO {table}(rowid, title, body) VALUES (?, ?, ?)"
        ))
        .bind(rowid)
        .bind(title)
        .bind(body)
        .execute(pool)
        .await
        .expect("insert into FTS5 table");
    }
}

/// Rowids matching `query` in `table`, best `bm25()` first.
async fn search(pool: &SqlitePool, table: &str, query: &str) -> Vec<i64> {
    sqlx::query_scalar(&format!(
        "SELECT rowid FROM {table} WHERE {table} MATCH ? ORDER BY bm25({table})"
    ))
    .bind(query)
    .fetch_all(pool)
    .await
    .expect("FTS5 search")
}

/// FTS5 string literal: double quotes make the whole text one phrase/substring.
fn fts_phrase(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

const SENTINEL_ROWID: i64 = 1_000;

/// Every on-disk state the sentinel scenario observed.
struct SentinelScenario {
    while_in_wal: Vec<FileScan>,
    after_checkpoint: Vec<FileScan>,
    after_close: Vec<FileScan>,
}

/// Index the sentinel among filler turns, search it both ways, and scan the
/// files while the pages are in the WAL, after a checkpoint, and after close.
async fn run_sentinel_scenario(
    log: &mut TestLog,
    dir: &Path,
    key: Option<&SymmetricKey>,
    sentinel: &Sentinel,
) -> SentinelScenario {
    let db = dir.join("history.sqlite");
    let pool = single_connection_pool(history_options(&db, key)).await;

    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .expect("read journal_mode");
    assert_eq!(
        journal_mode, "wal",
        "the history database must run in WAL mode"
    );

    create_fts_schema(&pool).await;
    for index in 0..64_i64 {
        let word = |offset: i64| FILLER_WORDS[((index + offset) % 16) as usize];
        let title = format!("{} {}", word(0), word(3));
        let body = format!(
            "{} {} {} {} {}",
            word(1),
            word(5),
            word(7),
            word(11),
            word(13)
        );
        insert_turn(&pool, index + 1, &title, &body).await;
    }
    insert_turn(&pool, SENTINEL_ROWID, "night watch notes", &sentinel.phrase).await;

    assert_eq!(
        search(&pool, "turns_words", &sentinel.word).await,
        vec![SENTINEL_ROWID],
        "unicode61 word search must find the sentinel"
    );
    assert_eq!(
        search(&pool, "turns_trigram", &fts_phrase(&sentinel.substring)).await,
        vec![SENTINEL_ROWID],
        "trigram substring search must find the sentinel"
    );
    let like_hits: Vec<i64> =
        sqlx::query_scalar("SELECT rowid FROM turns_trigram WHERE body LIKE ?")
            .bind(format!("%{}%", sentinel.substring))
            .fetch_all(&pool)
            .await
            .expect("trigram LIKE search");
    assert_eq!(
        like_hits,
        vec![SENTINEL_ROWID],
        "trigram-backed LIKE must find the sentinel"
    );

    let while_in_wal = scan_database_files(log, "in-wal", &db, sentinel);

    let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(PASSIVE)")
        .fetch_one(&pool)
        .await
        .expect("checkpoint WAL");
    assert_eq!(busy, 0, "the checkpoint must not be blocked");
    let after_checkpoint = scan_database_files(log, "after-checkpoint", &db, sentinel);

    pool.close().await;
    let after_close = scan_database_files(log, "after-close", &db, sentinel);

    SentinelScenario {
        while_in_wal,
        after_checkpoint,
        after_close,
    }
}

/// The verification test SDS2 names: a keyed database with an FTS5 trigram
/// index finds the sentinel by substring, and the sentinel's bytes appear in
/// none of the database, WAL or SHM files at any point. The database then
/// reopens with the key and refuses to open without it or with another key.
#[tokio::test]
async fn test_sqlcipher_fts5_trigram_roundtrip_and_no_plaintext_on_disk() {
    let mut log = TestLog::new("sqlcipher-fts5-trigram-no-plaintext");
    let dir = tempfile::tempdir().expect("tempdir");
    let key = SymmetricKey::generate();
    let sentinel = Sentinel::new();

    let scenario = run_sentinel_scenario(&mut log, dir.path(), Some(&key), &sentinel).await;

    let wal = scan_of(&scenario.while_in_wal, "history.sqlite-wal");
    assert!(
        wal.size > 0,
        "the indexed pages must have been written to the WAL"
    );
    assert!(
        scan_of(&scenario.after_checkpoint, "history.sqlite").size > 4096,
        "the checkpoint must have copied the pages into the main file"
    );
    for scan in scenario
        .while_in_wal
        .iter()
        .chain(&scenario.after_checkpoint)
        .chain(&scenario.after_close)
    {
        assert!(
            !scan.has_phrase,
            "{} holds the sentinel phrase in plaintext",
            scan.name
        );
        assert!(
            !scan.has_word,
            "{} holds the indexed sentinel word in plaintext",
            scan.name
        );
        assert!(
            !scan.has_plaintext_header,
            "{} has a plaintext SQLite header",
            scan.name
        );
    }

    // Reopen with the key: the index survived and still answers.
    let db = dir.path().join("history.sqlite");
    let pool = single_connection_pool(history_options(&db, Some(&key))).await;
    assert_eq!(
        search(&pool, "turns_trigram", &fts_phrase(&sentinel.substring)).await,
        vec![SENTINEL_ROWID]
    );
    pool.close().await;

    // Without the key, and with a different key, the file is not a database.
    let unkeyed_error = open_and_read_schema_error(history_options(&db, None)).await;
    log.record(format!("unkeyed open: {unkeyed_error}"));
    assert!(unkeyed_error.to_string().contains("file is not a database"));

    let wrong_key = SymmetricKey::generate();
    let wrong_error = open_and_read_schema_error(history_options(&db, Some(&wrong_key))).await;
    log.record(format!("wrong-key open: {wrong_error}"));
    assert!(wrong_error.to_string().contains("file is not a database"));
}

/// Open a pool and read the schema, expecting one of the two to fail. The
/// connect step already fails when the options carry a pragma that reads the
/// file (`journal_mode`); otherwise the schema read does.
async fn open_and_read_schema_error(options: SqliteConnectOptions) -> sqlx::Error {
    match SqlitePoolOptions::new().max_connections(1).connect_with(options).await {
        Err(error) => error,
        Ok(pool) => {
            let error = pool
                .fetch_one("SELECT count(*) FROM sqlite_master")
                .await
                .map(|_| ())
                .expect_err("the database must not be readable");
            pool.close().await;
            error
        }
    }
}

/// Negative control for the test above: the same scenario on an unkeyed
/// database leaves the sentinel readable on disk, in the WAL while the pages
/// are there and in the main file after the checkpoint. Without this, a scan
/// that could never find anything would make the keyed test pass vacuously.
#[tokio::test]
async fn test_unkeyed_fts5_database_leaves_sentinel_on_disk() {
    let mut log = TestLog::new("sqlcipher-negative-control-unkeyed");
    let dir = tempfile::tempdir().expect("tempdir");
    let sentinel = Sentinel::new();

    let scenario = run_sentinel_scenario(&mut log, dir.path(), None, &sentinel).await;

    let wal = scan_of(&scenario.while_in_wal, "history.sqlite-wal");
    assert!(
        wal.has_phrase,
        "the unkeyed WAL must hold the sentinel phrase"
    );
    assert!(
        wal.has_word,
        "the unkeyed WAL must hold the indexed sentinel word"
    );
    let main = scan_of(&scenario.after_checkpoint, "history.sqlite");
    assert!(
        main.has_phrase && main.has_word,
        "the checkpointed main file must hold the sentinel"
    );
    assert!(main.has_plaintext_header);
    assert!(scan_of(&scenario.after_close, "history.sqlite").has_phrase);
}

/// The engine is SQLCipher 4 on SQLite >= 3.34 (the `trigram` tokenizer's
/// first release), and a keyed connection reports this platform's provider:
/// CommonCrypto on macOS, the vendored OpenSSL elsewhere.
#[tokio::test]
async fn test_sqlcipher_engine_reports_platform_crypto_provider() {
    let mut log = TestLog::new("sqlcipher-engine-identity");
    let dir = tempfile::tempdir().expect("tempdir");
    let key = SymmetricKey::generate();
    let pool = single_connection_pool(history_options(
        &dir.path().join("identity.sqlite"),
        Some(&key),
    ))
    .await;
    let mut connection = pool.acquire().await.expect("acquire");
    let identity = engine_identity(&mut *connection).await.expect("engine identity");
    log.record(format!("{identity:?}"));

    let cipher_version = identity.cipher_version.as_deref().expect("SQLCipher must be linked");
    assert!(
        cipher_version.starts_with("4."),
        "unexpected SQLCipher version {cipher_version}"
    );
    let version: Vec<u32> = identity
        .sqlite_version
        .split('.')
        .map(|part| part.parse().expect("numeric SQLite version"))
        .collect();
    assert!(
        version >= vec![3, 34, 0],
        "SQLite {} predates the trigram tokenizer",
        identity.sqlite_version
    );
    assert_eq!(
        identity.cipher_provider.as_deref(),
        Some(EXPECTED_CIPHER_PROVIDER)
    );
}

/// `bm25()` with a title weight ranks a title hit above a body hit, and the
/// weights are what decide it: swapping them swaps the order.
#[tokio::test]
async fn test_sqlcipher_fts5_bm25_title_weight_orders_results() {
    let _log = TestLog::new("sqlcipher-fts5-bm25-weights");
    let dir = tempfile::tempdir().expect("tempdir");
    let key = SymmetricKey::generate();
    let pool =
        single_connection_pool(history_options(&dir.path().join("rank.sqlite"), Some(&key))).await;
    create_fts_schema(&pool).await;
    insert_turn(&pool, 1, "granite beacon", "a short note about the meadow").await;
    insert_turn(
        &pool,
        2,
        "weekly summary",
        "the orchard crew moved the granite slabs before the copper roof went up",
    )
    .await;

    let ranked = |title_weight: f64, body_weight: f64| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT rowid FROM turns_words WHERE turns_words MATCH 'granite' \
                 ORDER BY bm25(turns_words, ?, ?)",
            )
            .bind(title_weight)
            .bind(body_weight)
            .fetch_all(&pool)
            .await
            .expect("ranked search")
        }
    };
    assert_eq!(
        ranked(10.0, 1.0).await,
        vec![1, 2],
        "title weight must rank the title hit first"
    );
    assert_eq!(
        ranked(1.0, 10.0).await,
        vec![2, 1],
        "body weight must rank the body hit first"
    );
}

/// The number of forward migrations the ledger records once all are applied
/// (the migrator also lists the down halves of reversible migrations).
fn up_migration_count() -> usize {
    SQLITE_MIGRATOR
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .count()
}

/// Apply the real daemon migration set through a keyed migration pool whose
/// options match `connection.rs::sqlite_migration_connect_options`.
async fn create_migrated_keyed_database(db: &Path, key: &SymmetricKey) {
    let options = keyed_sqlite_connect_options(
        SqliteConnectOptions::new()
            .filename(db)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(60))
            .journal_mode(SqliteJournalMode::Wal)
            .pragma("synchronous", "FULL")
            .pragma("fullfsync", "ON")
            .pragma("wal_autocheckpoint", "100"),
        key,
    )
    .expect("key the migration options");
    let pool = single_connection_pool(options).await;
    let mut connection = pool.acquire().await.expect("acquire migration connection");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("daemon migrations must apply to a keyed database");
    drop(connection);
    pool.close().await;
}

/// `PRAGMA key` first in SQLx's migration pool: the complete daemon migration
/// set applies to a keyed file, which reopens with its schema intact and holds
/// no plaintext schema text.
#[tokio::test]
async fn test_sqlcipher_key_first_in_migration_pool_applies_daemon_migrations() {
    let mut log = TestLog::new("sqlcipher-migration-pool");
    let dir = tempfile::tempdir().expect("tempdir");
    let key = SymmetricKey::generate();
    let db = dir.path().join("daemon.sqlite");

    create_migrated_keyed_database(&db, &key).await;

    let bytes = std::fs::read(&db).expect("read migrated database");
    log.record(format!("migrated file size {}", bytes.len()));
    assert!(
        bytes.len() > 4096,
        "the migrated database must hold more than one page"
    );
    assert!(!bytes.starts_with(SQLITE_PLAINTEXT_HEADER));
    assert!(
        !contains(&bytes, b"CREATE TABLE"),
        "schema text must not be readable on disk"
    );
    assert!(!contains(&bytes, SCHEMA_MIGRATIONS_TABLE.as_bytes()));

    let pool = single_connection_pool(
        keyed_sqlite_connect_options(SqliteConnectOptions::new().filename(&db), &key)
            .expect("key the options"),
    )
    .await;
    let applied: i64 =
        sqlx::query_scalar(&format!("SELECT count(*) FROM {SCHEMA_MIGRATIONS_TABLE}"))
            .fetch_one(&pool)
            .await
            .expect("read migration ledger");
    let tables: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type = 'table'")
        .fetch_one(&pool)
        .await
        .expect("count tables");
    log.record(format!("applied migrations {applied}, tables {tables}"));
    assert_eq!(applied as usize, up_migration_count());
    assert!(
        tables > 10,
        "the daemon schema must be present, found {tables} tables"
    );
}

/// `PRAGMA key` first in a runtime `AnyPool`'s `after_connect`, followed by
/// the runtime pool's pragmas: every physical connection reads the migrated
/// keyed database and writes to it. The same pool without the key hook cannot
/// read the file, so the hook is what makes it work.
#[tokio::test]
async fn test_sqlcipher_key_first_in_any_pool_after_connect() {
    let mut log = TestLog::new("sqlcipher-any-pool-after-connect");
    install_default_drivers();
    let dir = tempfile::tempdir().expect("tempdir");
    let key = SymmetricKey::generate();
    let db = dir.path().join("daemon.sqlite");
    create_migrated_keyed_database(&db, &key).await;

    let url = sqlite_url_from_path(&db).expect("SQLite URL");
    let connect_options =
        keyed_any_connect_options(AnyConnectOptions::from_str(&url).expect("Any options"));

    let unkeyed = AnyPoolOptions::new()
        .max_connections(1)
        .connect_with(connect_options.clone())
        .await
        .expect("open unkeyed AnyPool");
    let unkeyed_error = unkeyed
        .fetch_one("SELECT count(*) FROM sqlite_master")
        .await
        .map(|_| ())
        .expect_err("an AnyPool without the key hook must not read the database");
    log.record(format!("unkeyed AnyPool: {unkeyed_error}"));
    assert!(unkeyed_error.to_string().contains("file is not a database"));
    unkeyed.close().await;

    let hook_key = key.clone();
    let pool = AnyPoolOptions::new()
        .min_connections(2)
        .max_connections(2)
        .after_connect(move |connection, _meta| {
            let key = hook_key.clone();
            Box::pin(async move {
                let identity = key_connection(connection, &key).await?;
                if identity.cipher_provider.as_deref() != Some(EXPECTED_CIPHER_PROVIDER) {
                    return Err(sqlx::Error::Protocol(format!(
                        "unexpected SQLCipher provider {:?}",
                        identity.cipher_provider
                    )));
                }
                for (_, statement) in SQLITE_RUNTIME_CONNECTION_PRAGMAS {
                    connection.execute(statement).await?;
                }
                Ok(())
            })
        })
        .connect_with(connect_options)
        .await
        .expect("open keyed AnyPool");

    // Hold both connections at once so both went through the hook.
    let mut first = pool.acquire().await.expect("first connection");
    let mut second = pool.acquire().await.expect("second connection");
    let expected = up_migration_count() as i64;
    for connection in [&mut first, &mut second] {
        let applied: i64 = (&mut **connection)
            .fetch_one(format!("SELECT count(*) FROM {SCHEMA_MIGRATIONS_TABLE}").as_str())
            .await
            .expect("read migration ledger through AnyPool")
            .try_get(0)
            .expect("decode count");
        assert_eq!(applied, expected);
        let busy_timeout: i64 = (&mut **connection)
            .fetch_one("PRAGMA busy_timeout")
            .await
            .expect("read busy_timeout")
            .try_get(0)
            .expect("decode busy_timeout");
        assert_eq!(busy_timeout, 60_000, "runtime pragmas must follow the key");
    }
    (&mut *first)
        .execute("CREATE TABLE spike_probe(note TEXT NOT NULL)")
        .await
        .expect("write through first connection");
    (&mut *first)
        .execute("INSERT INTO spike_probe(note) VALUES ('written through AnyPool')")
        .await
        .expect("insert through first connection");
    let note: String = (&mut *second)
        .fetch_one("SELECT note FROM spike_probe")
        .await
        .expect("read through second connection")
        .try_get(0)
        .expect("decode note");
    assert_eq!(note, "written through AnyPool");
    drop(first);
    drop(second);
    pool.close().await;
}

/// Unkeyed connections are plain SQLite. A Chromium-style cookie database
/// written and reopened read-only through rusqlite (as the cookie importer and
/// the agent adapters open theirs) keeps a plaintext header and its rows, a
/// plain SQLx pool reads it too, and keying a connection to it is refused
/// rather than silently treating plaintext pages as ciphertext.
#[tokio::test]
async fn test_unkeyed_connections_behave_as_plain_sqlite() {
    let mut log = TestLog::new("sqlcipher-unkeyed-plain-sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("Cookies");
    {
        let connection = rusqlite::Connection::open(&db).expect("create cookie database");
        connection
            .execute_batch(
                "CREATE TABLE cookies(creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL, \
                 name TEXT NOT NULL, value TEXT NOT NULL, encrypted_value BLOB NOT NULL); \
                 INSERT INTO cookies VALUES (13370000000000000, '.example.test', 'session_hint', \
                 'invented-cookie-value', x'7631300102');",
            )
            .expect("populate cookie database");
        let cipher_version: Option<String> =
            connection.query_row("PRAGMA cipher_version", [], |row| row.get(0)).ok();
        log.record(format!("rusqlite engine cipher_version {cipher_version:?}"));
        assert!(
            cipher_version.is_some(),
            "rusqlite must share the SQLCipher engine"
        );
    }

    let bytes = std::fs::read(&db).expect("read cookie database");
    assert!(
        bytes.starts_with(SQLITE_PLAINTEXT_HEADER),
        "an unkeyed database must stay plaintext"
    );
    assert!(contains(&bytes, b"invented-cookie-value"));

    let read_only = rusqlite::Connection::open_with_flags(
        &db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open cookie database read-only");
    let (host, value): (String, String) = read_only
        .query_row("SELECT host_key, value FROM cookies", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .expect("read cookie row");
    assert_eq!(
        (host.as_str(), value.as_str()),
        (".example.test", "invented-cookie-value")
    );
    drop(read_only);

    let plain = single_connection_pool(SqliteConnectOptions::new().filename(&db)).await;
    let name: String = sqlx::query_scalar("SELECT name FROM cookies")
        .fetch_one(&plain)
        .await
        .expect("read through an unkeyed SQLx pool");
    assert_eq!(name, "session_hint");
    plain.close().await;

    // Statement logging off: `key_connection` runs `PRAGMA key` with the key in
    // its text, and SQLx would log that statement.
    let keyed = single_connection_pool(
        SqliteConnectOptions::new().filename(&db).disable_statement_logging(),
    )
    .await;
    let mut connection = keyed.acquire().await.expect("acquire");
    let error = key_connection(&mut *connection, &SymmetricKey::generate())
        .await
        .expect_err("keying a plaintext database must fail");
    log.record(format!("keying plaintext database: {error}"));
    assert!(error.to_string().contains("file is not a database"));
}

/// An existing plaintext database is converted to a keyed one with
/// `sqlcipher_export` (the SDS3 path for `daemon.sqlite`): the copy holds every
/// row, opens only with the key, and none of the plaintext survives in it.
#[tokio::test]
async fn test_sqlcipher_export_encrypts_existing_plaintext_database() {
    let mut log = TestLog::new("sqlcipher-export-plaintext");
    let dir = tempfile::tempdir().expect("tempdir");
    let key = SymmetricKey::generate();
    let sentinel = Sentinel::new();
    let plain_path = dir.path().join("plain.sqlite");
    let encrypted_path = dir.path().join("encrypted.sqlite");

    let plain = single_connection_pool(history_options(&plain_path, None)).await;
    plain
        .execute("CREATE TABLE channel_messages(id INTEGER PRIMARY KEY, content TEXT NOT NULL)")
        .await
        .expect("create table");
    for (id, content) in [(1, "routine status update"), (2, sentinel.phrase.as_str())] {
        sqlx::query("INSERT INTO channel_messages(id, content) VALUES (?, ?)")
            .bind(id)
            .bind(content)
            .execute(&plain)
            .await
            .expect("insert message");
    }
    let attach = format!(
        "ATTACH DATABASE '{}' AS encrypted KEY 'x''{}'''",
        encrypted_path.display().to_string().replace('\'', "''"),
        hex::encode(key.as_bytes())
    );
    let mut connection = plain.acquire().await.expect("acquire");
    (&mut *connection)
        .execute(attach.as_str())
        .await
        .expect("attach keyed database");
    drop(attach);
    (&mut *connection)
        .fetch_optional("SELECT sqlcipher_export('encrypted')")
        .await
        .expect("sqlcipher_export");
    (&mut *connection).execute("DETACH DATABASE encrypted").await.expect("detach");
    drop(connection);
    plain.close().await;

    let bytes = std::fs::read(&encrypted_path).expect("read exported database");
    log.record(format!("exported file size {}", bytes.len()));
    assert!(!bytes.is_empty());
    assert!(!bytes.starts_with(SQLITE_PLAINTEXT_HEADER));
    assert!(!contains(&bytes, sentinel.phrase.as_bytes()));

    let encrypted = single_connection_pool(history_options(&encrypted_path, Some(&key))).await;
    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, content FROM channel_messages ORDER BY id")
            .fetch_all(&encrypted)
            .await
            .expect("read exported rows with the key");
    assert_eq!(
        rows,
        vec![
            (1, "routine status update".to_owned()),
            (2, sentinel.phrase.clone())
        ]
    );
}

/// Every tracing event this test process emits, rendered as `target` followed
/// by each field's name and value.
///
/// A global subscriber, not a thread-local one: sqlx-sqlite runs each
/// connection's statements, and so emits its `sqlx::query` events, on a
/// dedicated worker thread.
fn captured_tracing_events() -> Arc<Mutex<Vec<String>>> {
    static EVENTS: OnceLock<Arc<Mutex<Vec<String>>>> = OnceLock::new();
    EVENTS
        .get_or_init(|| {
            let events = Arc::new(Mutex::new(Vec::new()));
            let subscriber = tracing_subscriber::registry().with(CaptureLayer(events.clone()));
            tracing::subscriber::set_global_default(subscriber)
                .expect("install the capturing tracing subscriber");
            events
        })
        .clone()
}

/// Records every event at every level; the registry enables all of them.
struct CaptureLayer(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut rendered = format!("{}:", event.metadata().target());
        event.record(&mut FieldRenderer(&mut rendered));
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(rendered);
    }
}

struct FieldRenderer<'a>(&'a mut String);

impl tracing::field::Visit for FieldRenderer<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let _ = write!(self.0, " {}={value}", field.name());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

/// The events (rendered as above) that contain `key` in hex, either case.
fn events_containing_key(events: &Mutex<Vec<String>>, key: &SymmetricKey) -> usize {
    let lower = hex::encode(key.as_bytes());
    let upper = lower.to_uppercase();
    events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|event| event.contains(&lower) || event.contains(&upper))
        .count()
}

/// The key never reaches a log through either keyed pool shape.
///
/// SQLx logs the text of every statement (target `sqlx::query`), and the
/// `PRAGMA key` text holds the key. Both pools below ask for statement logging
/// at `INFO` before the keying helper is applied, as a caller with verbose
/// logging configured would; the helpers must still turn it off. A capturing
/// global subscriber records every event of the process. The control pool
/// keys through `key_connection` on options that log statements, and its key
/// must show up in the capture: that proves the search would find a leaked
/// key, and shows why `key_connection` needs `keyed_any_connect_options`.
#[tokio::test]
async fn test_sqlcipher_key_never_reaches_statement_logs() {
    let mut log = TestLog::new("sqlcipher-key-never-logged");
    let events = captured_tracing_events();
    install_default_drivers();
    let dir = tempfile::tempdir().expect("tempdir");

    // Migration-pool shape: `SqliteConnectOptions` keyed by the helper.
    let key = SymmetricKey::generate();
    let db = dir.path().join("history.sqlite");
    let sqlite_pool = single_connection_pool(
        keyed_sqlite_connect_options(
            SqliteConnectOptions::new()
                .filename(&db)
                .create_if_missing(true)
                .log_statements(log::LevelFilter::Info),
            &key,
        )
        .expect("key the options"),
    )
    .await;
    sqlite_pool
        .execute("CREATE TABLE probe(note TEXT NOT NULL)")
        .await
        .expect("create table through the keyed SQLite pool");
    sqlite_pool
        .execute("INSERT INTO probe(note) VALUES ('keyed')")
        .await
        .expect("insert through the keyed SQLite pool");
    sqlite_pool.close().await;

    // Runtime shape: an `AnyPool` keyed in `after_connect`.
    let url = sqlite_url_from_path(&db).expect("SQLite URL");
    let hook_key = key.clone();
    let any_pool = AnyPoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _meta| {
            let key = hook_key.clone();
            Box::pin(async move { key_connection(connection, &key).await.map(|_| ()) })
        })
        .connect_with(keyed_any_connect_options(
            AnyConnectOptions::from_str(&url)
                .expect("Any options")
                .log_statements(log::LevelFilter::Info),
        ))
        .await
        .expect("open keyed AnyPool");
    let note: String = any_pool
        .fetch_one("SELECT note FROM probe")
        .await
        .expect("read through the keyed AnyPool")
        .try_get(0)
        .expect("decode note");
    assert_eq!(note, "keyed");
    any_pool.close().await;

    let leaked = events_containing_key(&events, &key);
    log.record(format!(
        "events naming the key of the keyed pools: {leaked}"
    ));
    assert_eq!(leaked, 0, "the key must not appear in any tracing event");

    // Control: the same `after_connect` keying on options that log statements.
    let control_key = SymmetricKey::generate();
    let control_db = dir.path().join("control.sqlite");
    let creator = single_connection_pool(history_options(&control_db, Some(&control_key))).await;
    creator
        .execute("CREATE TABLE probe(note TEXT NOT NULL)")
        .await
        .expect("create control database");
    creator.close().await;
    let control_url = sqlite_url_from_path(&control_db).expect("control SQLite URL");
    let hook_key = control_key.clone();
    let control_pool = AnyPoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _meta| {
            let key = hook_key.clone();
            Box::pin(async move { key_connection(connection, &key).await.map(|_| ()) })
        })
        .connect_with(
            AnyConnectOptions::from_str(&control_url)
                .expect("control Any options")
                .log_statements(log::LevelFilter::Info),
        )
        .await
        .expect("open control AnyPool");
    control_pool
        .fetch_one("SELECT count(*) FROM probe")
        .await
        .expect("read through the control AnyPool");
    control_pool.close().await;

    let control_leaks = events_containing_key(&events, &control_key);
    log.record(format!("events naming the control key: {control_leaks}"));
    assert!(
        control_leaks > 0,
        "the capture must see a key that a logging pool emits, or the check above proves nothing"
    );
}
