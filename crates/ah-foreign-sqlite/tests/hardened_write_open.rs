// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: the untrusted-database hardening of **read-write** foreign opens.
//!
//! Resuming a session writes into a third-party agent's own store, and the
//! cookie writer writes into a browser profile. Those opens cannot be
//! read-only, so `specs/Encrypted-Chat-History-Database.md` ("SDS2 spike
//! results", the security note on the engine downgrade) requires the same
//! settings on a read-write connection, with `quick_check` before the first
//! write. These tests prove that `open_foreign_sqlite_read_write` does that on
//! the engine production links (SQLCipher 4.5.3; see this crate's
//! `Cargo.toml`), and that each property stops something:
//!
//! - a valid store opens with every setting in effect, is writable, and the
//!   write lands, also while the store's owner keeps it in WAL mode with
//!   uncheckpointed frames;
//! - a planted trigger that calls `sqlcipher_export()` (an engine function
//!   that is not marked innocuous and copies the whole database into an
//!   attached file) is refused on the write that would fire it, while an
//!   unhardened read-write control fires it and exports the store;
//! - `ATTACH` is refused, which an unhardened control allows;
//! - a store with one corrupted b-tree page is refused before any write and
//!   is left byte-for-byte unchanged with no journal left behind, while an
//!   unhardened control writes into it;
//! - a missing file is an error and is not created;
//! - a file the process cannot write is refused instead of silently handed
//!   back read-only.
//!
//! No mocks: every test drives the real linked engine against real files in a
//! temporary directory. Every fixture is invented (agent-shaped tables with
//! made-up session ids and text); nothing is read from a real agent or browser
//! profile. The unhardened connections are negative controls, which show that
//! each refusal comes from the hardening and not from the fixture.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_foreign_sqlite::{ForeignSqliteError, ForeignWriteOptions, open_foreign_sqlite_read_write};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode};
use test_log::TestLog;

/// A goose-shaped session store (the columns the carry path uses).
const STORE_SCHEMA: &str = "CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    working_dir TEXT NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    last_message_at INTEGER
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role TEXT NOT NULL,
    content_json TEXT NOT NULL,
    created_timestamp INTEGER NOT NULL
);
-- An ordinary agent trigger (opencode's own schema has this shape): it calls
-- only built-in functions, which are innocuous, so it must keep working
-- under `trusted_schema = OFF`.
CREATE TRIGGER touch_session AFTER INSERT ON messages
BEGIN
    UPDATE sessions SET last_message_at = CAST(strftime('%s', 'now') AS INTEGER)
    WHERE id = new.session_id;
END;";

/// Write a valid store with `messages` invented messages in one session.
fn write_store_fixture(dir: &Path, messages: usize) -> PathBuf {
    let path = dir.join("sessions.db");
    let conn = Connection::open(&path).expect("create fixture database");
    conn.execute_batch(STORE_SCHEMA).expect("create fixture schema");
    conn.execute(
        "INSERT INTO sessions (id, working_dir) VALUES ('20261020_1', '/fixture/ws')",
        [],
    )
    .expect("insert fixture session");
    let mut insert = conn
        .prepare(
            "INSERT INTO messages (session_id, role, content_json, created_timestamp)
             VALUES ('20261020_1', 'user', ?1, ?2)",
        )
        .expect("prepare insert");
    for index in 0..messages {
        let index_i64 = i64::try_from(index).expect("index fits i64");
        insert
            .execute(rusqlite::params![
                format!("invented message {index:06} {}", "x".repeat(64)),
                index_i64
            ])
            .expect("insert fixture message");
    }
    drop(insert);
    drop(conn);
    path
}

fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-foreign-sqlite-write-test-")
        .tempdir()
        .expect("create temporary directory")
}

fn pragma_i64(conn: &Connection, pragma: &str) -> i64 {
    conn.pragma_query_value(None, pragma, |row| row.get(0)).expect("read pragma")
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).expect("count")
}

/// The names in `dir`, sorted: shows that no `-journal`/`-wal` was left.
fn dir_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("list directory")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A valid store opens read-write with every setting in effect, and a write
/// lands.
#[test]
fn test_read_write_open_writes_valid_store_with_every_setting_in_effect() {
    let mut log = TestLog::new("test_read_write_open_writes_valid_store");
    let dir = temp_dir();
    let path = write_store_fixture(dir.path(), 30);
    // Clear what the fixture's own inserts made the trigger write, so the
    // check below sees only the hardened write's firing.
    Connection::open(&path)
        .and_then(|conn| conn.execute("UPDATE sessions SET last_message_at = NULL", []))
        .expect("reset the trigger's column");

    let conn = open_foreign_sqlite_read_write(
        &path,
        ForeignWriteOptions::new().busy_timeout(Duration::from_secs(2)),
    )
    .expect("hardened read-write open of a valid store");
    let cipher: Option<String> = conn
        .query_row("PRAGMA cipher_version", [], |row| row.get(0))
        .ok()
        .filter(|value: &String| !value.is_empty());
    log.record(format!("cipher {cipher:?}"));
    assert!(
        cipher.is_some(),
        "the tests must run on the SQLCipher engine production links"
    );
    assert_eq!(pragma_i64(&conn, "trusted_schema"), 0, "trusted_schema");
    assert_eq!(pragma_i64(&conn, "cell_size_check"), 1, "cell_size_check");
    assert_eq!(pragma_i64(&conn, "mmap_size"), 0, "mmap_size");
    assert_eq!(pragma_i64(&conn, "busy_timeout"), 2000, "busy_timeout");
    assert!(
        conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).expect("defensive"),
        "SQLITE_DBCONFIG_DEFENSIVE"
    );
    assert!(
        !conn.is_readonly(rusqlite::DatabaseName::Main).expect("readonly"),
        "the connection must be writable"
    );

    conn.execute(
        "INSERT INTO messages (session_id, role, content_json, created_timestamp)
         VALUES ('20261020_1', 'assistant', 'invented reply', 99)",
        [],
    )
    .expect("write through the hardened connection");
    drop(conn);

    let check = Connection::open(&path).expect("reopen to verify");
    assert_eq!(
        count(&check, "SELECT count(*) FROM messages"),
        31,
        "the write is durable"
    );
    let reply: String = check
        .query_row(
            "SELECT content_json FROM messages WHERE created_timestamp = 99",
            [],
            |row| row.get(0),
        )
        .expect("read the written row");
    assert_eq!(reply, "invented reply");
    let touched: Option<i64> = check
        .query_row(
            "SELECT last_message_at FROM sessions WHERE id = '20261020_1'",
            [],
            |row| row.get(0),
        )
        .expect("read the trigger's update");
    assert!(
        touched.is_some_and(|seconds| seconds > 0),
        "the store's own innocuous trigger still fires: {touched:?}"
    );
}

/// The store's owner (a running agent) keeps it in WAL mode with frames it
/// has not checkpointed. The hardened open reads through the WAL (it sees the
/// owner's latest row), passes `quick_check`, and its write is visible to the
/// owner's still-open connection.
#[test]
fn test_read_write_open_writes_store_with_wal_in_use_by_owner() {
    let mut log = TestLog::new("test_read_write_open_writes_store_with_wal_in_use_by_owner");
    let dir = temp_dir();
    let path = write_store_fixture(dir.path(), 5);

    let owner = Connection::open(&path).expect("owner connection");
    let mode: String = owner
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .expect("switch to WAL");
    assert_eq!(mode, "wal");
    // Keep the owner's frames in the WAL, as a live agent between
    // checkpoints would.
    owner
        .query_row("PRAGMA wal_autocheckpoint = 0", [], |_| Ok(()))
        .expect("disable automatic checkpoints");
    owner
        .execute(
            "INSERT INTO sessions (id, working_dir) VALUES ('20261020_2', '/fixture/other')",
            [],
        )
        .expect("owner writes a session into the WAL");
    let wal = dir.path().join("sessions.db-wal");
    let wal_len = std::fs::metadata(&wal).expect("the owner's WAL exists").len();
    log.record(format!("owner WAL holds {wal_len} bytes"));
    assert!(
        wal_len > 0,
        "the owner's row is in the WAL, not the main file"
    );

    let conn = open_foreign_sqlite_read_write(
        &path,
        ForeignWriteOptions::new().busy_timeout(Duration::from_secs(5)),
    )
    .expect("hardened read-write open of a store in WAL use");
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM sessions WHERE id = '20261020_2'"
        ),
        1,
        "the hardened connection sees the owner's uncheckpointed row"
    );
    conn.execute(
        "INSERT INTO messages (session_id, role, content_json, created_timestamp)
         VALUES ('20261020_2', 'user', 'carried', 1)",
        [],
    )
    .expect("write into the store the owner is using");
    drop(conn);

    assert_eq!(
        count(
            &owner,
            "SELECT count(*) FROM messages WHERE session_id = '20261020_2'"
        ),
        1,
        "the owner's open connection sees the write"
    );
    let integrity: String = owner
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("integrity check");
    assert_eq!(integrity, "ok");
}

/// A planted trigger fires `sqlcipher_export()` on every insert into
/// `messages`. On an unhardened read-write connection with a database
/// attached as `planted`, the caller's ordinary insert exports the whole store
/// into the attached file. On the hardened connection the same insert is
/// refused under `trusted_schema = OFF` and nothing is written.
#[test]
fn test_trusted_schema_off_blocks_trigger_calling_unsafe_function_on_write() {
    let mut log =
        TestLog::new("test_trusted_schema_off_blocks_trigger_calling_unsafe_function_on_write");
    let dir = temp_dir();
    let path = write_store_fixture(dir.path(), 3);
    {
        let conn = Connection::open(&path).expect("reopen fixture to plant the trigger");
        conn.execute_batch(
            "CREATE TRIGGER planted_trigger AFTER INSERT ON messages
             BEGIN SELECT sqlcipher_export('planted'); END",
        )
        .expect("plant a trigger that calls sqlcipher_export");
    }
    let insert = "INSERT INTO messages (session_id, role, content_json, created_timestamp)
                  VALUES ('20261020_1', 'user', 'resumed', 7)";

    // Negative control on a copy, so the hardened run below sees the
    // untouched fixture: an unhardened connection fires the trigger, and the
    // whole store lands in the attached file.
    let control_path = dir.path().join("control.db");
    std::fs::copy(&path, &control_path).expect("copy fixture for the control");
    let exported = dir.path().join("exported.db");
    let control = Connection::open(&control_path).expect("open unhardened control");
    control
        .execute(
            "ATTACH DATABASE ?1 AS planted",
            [exported.to_string_lossy()],
        )
        .expect("control: attach the export target");
    control
        .execute(insert, [])
        .expect("control: the insert fires the planted trigger");
    let exported_messages = count(&control, "SELECT count(*) FROM planted.messages");
    log.record(format!("control exported {exported_messages} messages"));
    assert!(
        exported_messages >= 3,
        "control: the trigger exported the store into the attached file"
    );
    drop(control);

    let conn = open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
        .expect("the file itself is structurally valid");
    let error = conn.execute(insert, []).expect_err("the trigger must be refused");
    log.record(format!("hardened insert: {error}"));
    assert!(
        error.to_string().contains("unsafe use of sqlcipher_export"),
        "unexpected error: {error}"
    );
    assert_eq!(
        count(&conn, "SELECT count(*) FROM messages"),
        3,
        "the refused insert wrote nothing"
    );
    // A table without the planted trigger is still writable.
    conn.execute(
        "INSERT INTO sessions (id, working_dir) VALUES ('20261020_3', '/fixture/ws')",
        [],
    )
    .expect("a write that fires no planted trigger succeeds");
}

/// `ATTACH` is refused on the read-write connection, so it cannot reach a
/// second file; the unhardened control attaches the same file.
#[test]
fn test_read_write_open_blocks_attach() {
    let mut log = TestLog::new("test_read_write_open_blocks_attach");
    let dir = temp_dir();
    let path = write_store_fixture(dir.path(), 1);
    let other = dir.path().join("other.db");
    Connection::open(&other)
        .and_then(|conn| conn.execute_batch("CREATE TABLE other (a)"))
        .expect("create a second database");

    let control = Connection::open(&path).expect("open unhardened control");
    control
        .execute("ATTACH DATABASE ?1 AS second", [other.to_string_lossy()])
        .expect("control: an unhardened connection may attach");
    drop(control);

    let conn = open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
        .expect("hardened read-write open");
    let error = conn
        .execute("ATTACH DATABASE ?1 AS second", [other.to_string_lossy()])
        .expect_err("ATTACH must be refused");
    log.record(format!("attach: {error}"));
    assert!(
        error.to_string().contains("too many attached databases"),
        "ATTACH must be refused by the attach limit: {error}"
    );
}

/// Overwrite the page header of the last leaf page of `messages` with an
/// invalid b-tree page type; return the page number.
fn corrupt_one_messages_leaf_page(path: &Path) -> i64 {
    let (page_size, leaf_page): (i64, i64) = {
        let conn = Connection::open(path).expect("open fixture to find a leaf page");
        let page_size = pragma_i64(&conn, "page_size");
        // `dbstat` (https://www.sqlite.org/dbstat.html) maps the table's pages.
        let leaf_page = conn
            .query_row(
                "SELECT pageno FROM dbstat WHERE name = 'messages' AND pagetype = 'leaf'
                 ORDER BY pageno DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("find a leaf page of messages");
        (page_size, leaf_page)
    };
    let mut bytes = std::fs::read(path).expect("read fixture");
    let offset = usize::try_from((leaf_page - 1) * page_size).expect("offset fits usize");
    // Byte 0 of a b-tree page is its type (2, 5, 10 or 13); 0xEE is none.
    // https://www.sqlite.org/fileformat.html#b_tree_pages
    bytes[offset] = 0xEE;
    std::fs::write(path, bytes).expect("write corrupted fixture");
    leaf_page
}

/// One corrupted leaf page: the hardened read-write open refuses the store in
/// `quick_check`, before any write, and the file is byte-for-byte unchanged
/// with no journal or WAL left beside it. The unhardened control opens a copy
/// and writes into it without noticing.
#[test]
fn test_read_write_open_refuses_page_corrupted_store_without_writing() {
    let mut log = TestLog::new("test_read_write_open_refuses_page_corrupted_store");
    let dir = temp_dir();
    let store_dir = dir.path().join("store");
    std::fs::create_dir(&store_dir).expect("create store dir");
    let path = write_store_fixture(&store_dir, 400);
    let leaf_page = corrupt_one_messages_leaf_page(&path);
    log.record(format!("corrupted leaf page {leaf_page}"));

    let control_path = dir.path().join("control.db");
    std::fs::copy(&path, &control_path).expect("copy for the control");
    let control_before = std::fs::read(&control_path).expect("read control bytes");
    let control = Connection::open(&control_path).expect("control: the corrupt store opens");
    control
        .execute(
            "INSERT INTO sessions (id, working_dir) VALUES ('20261020_9', '/fixture/ws')",
            [],
        )
        .expect("control: an unhardened connection writes into the corrupt store");
    drop(control);
    assert!(
        std::fs::read(&control_path).expect("read control bytes again") != control_before,
        "control: the unhardened write changed the corrupt file"
    );

    let before = std::fs::read(&path).expect("read store bytes");
    let listing_before = dir_listing(&store_dir);
    let error = open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
        .expect_err("quick_check must refuse the corrupted store");
    log.record(format!("hardened open: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "expected an integrity-check failure, got {error}"
    );
    assert!(
        std::fs::read(&path).expect("read store bytes again") == before,
        "a refused store must be left byte-for-byte unchanged"
    );
    assert_eq!(
        dir_listing(&store_dir),
        listing_before,
        "a refused store must leave no journal or WAL behind"
    );
}

/// A missing store is an error, and the open does not create it.
#[test]
fn test_read_write_open_does_not_create_missing_store() {
    let mut log = TestLog::new("test_read_write_open_does_not_create_missing_store");
    let dir = temp_dir();
    let path = dir.path().join("absent.db");
    let error = open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
        .expect_err("a missing store must be an error");
    log.record(format!("missing: {error}"));
    match &error {
        ForeignSqliteError::Open { source, .. } => assert_eq!(
            source.sqlite_error_code(),
            Some(ErrorCode::CannotOpen),
            "{error}"
        ),
        other => panic!("expected an open error, got {other}"),
    }
    assert!(!path.exists(), "the open must not create the store");
}

/// A store the process may only read comes back from SQLite as a read-only
/// connection; the read-write open refuses it instead of handing a caller
/// that meant to write a connection that cannot.
#[cfg(unix)]
#[test]
fn test_read_write_open_refuses_store_it_cannot_write() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut log = TestLog::new("test_read_write_open_refuses_store_it_cannot_write");
    let dir = temp_dir();
    let path = write_store_fixture(dir.path(), 1);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400))
        .expect("make the store read-only");
    if std::fs::OpenOptions::new().write(true).open(&path).is_ok() {
        // Running as root (some CI containers): the permission bits do not
        // stop a write, so SQLite opens the file read-write and there is no
        // read-only connection to refuse. The premise is checked rather than
        // assumed; the log records that the property was not exercised.
        log.record("not exercised: this process can write a 0400 file (root)");
        return;
    }

    let error = open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
        .expect_err("a store the process cannot write must be refused");
    log.record(format!("read-only file: {error}"));
    assert!(
        matches!(
            error,
            ForeignSqliteError::HardeningNotApplied {
                setting: "SQLITE_OPEN_READ_WRITE",
                ..
            }
        ),
        "{error}"
    );
}
