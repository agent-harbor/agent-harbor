// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: the untrusted-database hardening of foreign SQLite opens.
//!
//! `specs/Encrypted-Chat-History-Database.md` ("SDS2 spike results", the
//! security note on the engine downgrade) accepts SQLite 3.39.4 only if every
//! open of a database Agent Harbor did not create is read-only, sets
//! `trusted_schema = OFF`, `cell_size_check = ON` and
//! `SQLITE_DBCONFIG_DEFENSIVE`, and runs `PRAGMA quick_check` first. These
//! tests prove that `open_foreign_sqlite` does all of that on the engine
//! production links (SQLCipher 4.5.3; see this crate's `Cargo.toml`), and that
//! each property actually stops something:
//!
//! - a valid cookie-store fixture opens and reads, read-only and immutable;
//! - the connection cannot write: not a row, not the schema, not an attached
//!   file, and `writable_schema` stays off; the file is byte-identical after;
//! - a view that calls `sqlcipher_export()` (an engine function that is not
//!   marked innocuous and writes to an attached database) is refused under
//!   the hardening, while an unhardened read-only connection runs it;
//! - a file with one corrupted b-tree page, which an unhardened connection
//!   opens and reads its schema from, is rejected by `quick_check`; a polling
//!   open (no whole-file scan) contains the same corruption as a query error;
//! - a file that is not a database is rejected;
//! - `PrivateSnapshot` validates a private copy and refuses a store whose
//!   `cookies` is a view or a virtual table;
//! - the bounded scan (`quick_check(<table>)`) verifies the named table and
//!   leaves the rest of the file unread, refuses a corrupt page in that
//!   table, and cannot be emptied by a view or virtual table under the name.
//!
//! No mocks: every test drives the real linked engine against real files in a
//! temporary directory. Every fixture is invented (hosts under `.test`, no real
//! account, cookie or profile); nothing is read from a real browser profile.
//! The unhardened connections are negative controls, which show that each
//! refusal comes from the hardening and not from the fixture.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::{Path, PathBuf};

use ah_foreign_sqlite::{
    ForeignOpenOptions, ForeignSqliteError, PrivateSnapshot, open_foreign_sqlite,
};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use test_log::TestLog;

/// A Chromium-shaped `cookies` table (the columns the readers select).
const COOKIES_SCHEMA: &str = "CREATE TABLE cookies (
    creation_utc INTEGER NOT NULL,
    host_key TEXT NOT NULL,
    name TEXT NOT NULL,
    value TEXT NOT NULL DEFAULT '',
    encrypted_value BLOB NOT NULL DEFAULT x'',
    path TEXT NOT NULL DEFAULT '/',
    expires_utc INTEGER NOT NULL DEFAULT 0,
    is_secure INTEGER NOT NULL DEFAULT 0,
    is_httponly INTEGER NOT NULL DEFAULT 0,
    samesite INTEGER NOT NULL DEFAULT -1
)";

/// Write a valid cookie store with `rows` invented cookies and return its path.
fn write_cookie_fixture(dir: &Path, rows: usize) -> PathBuf {
    let path = dir.join("Cookies");
    let conn = Connection::open(&path).expect("create fixture database");
    conn.execute_batch(COOKIES_SCHEMA).expect("create cookies table");
    let mut insert = conn
        .prepare(
            "INSERT INTO cookies (creation_utc, host_key, name, value, expires_utc)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .expect("prepare insert");
    for index in 0..rows {
        let index_i64 = i64::try_from(index).expect("row index fits i64");
        insert
            .execute(rusqlite::params![
                13_300_000_000_000_000_i64 + index_i64,
                format!(".fixture-{}.example.test", index % 7),
                format!("fixture_cookie_{index}"),
                format!("invented-value-{index:06}-{}", "x".repeat(48)),
                13_400_000_000_000_000_i64,
            ])
            .expect("insert fixture cookie");
    }
    drop(insert);
    drop(conn);
    path
}

/// Unhardened read-only connection: the negative control.
fn open_unhardened(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open unhardened control connection")
}

fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-foreign-sqlite-test-")
        .tempdir()
        .expect("create temporary directory")
}

fn pragma_i64(conn: &Connection, pragma: &str) -> i64 {
    conn.pragma_query_value(None, pragma, |row| row.get(0)).expect("read pragma")
}

fn sqlite_error_code(error: &rusqlite::Error) -> Option<ErrorCode> {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => Some(failure.code),
        _ => None,
    }
}

/// A valid store opens, every hardening setting is in effect, and the rows
/// read back; the immutable mode reads the same rows. The engine is the
/// SQLCipher build production links.
#[test]
fn test_hardened_open_reads_valid_fixture_with_every_setting_in_effect() {
    let mut log = TestLog::new("test_hardened_open_reads_valid_fixture");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 40);

    for options in [
        ForeignOpenOptions::new(),
        ForeignOpenOptions::new().immutable(),
    ] {
        let conn = open_foreign_sqlite(&path, options).expect("hardened open of a valid store");
        let version: String = conn
            .query_row("SELECT sqlite_version()", [], |row| row.get(0))
            .expect("version");
        let cipher: Option<String> = conn
            .query_row("PRAGMA cipher_version", [], |row| row.get(0))
            .ok()
            .filter(|value: &String| !value.is_empty());
        log.record(format!("{options:?}: sqlite {version}, cipher {cipher:?}"));
        assert!(
            cipher.is_some(),
            "the tests must run on the SQLCipher engine production links"
        );

        assert_eq!(pragma_i64(&conn, "trusted_schema"), 0, "trusted_schema");
        assert_eq!(pragma_i64(&conn, "cell_size_check"), 1, "cell_size_check");
        assert_eq!(pragma_i64(&conn, "mmap_size"), 0, "mmap_size");
        assert!(
            conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).expect("defensive"),
            "SQLITE_DBCONFIG_DEFENSIVE"
        );
        assert!(
            conn.is_readonly(rusqlite::DatabaseName::Main).expect("readonly"),
            "read-only"
        );

        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM cookies WHERE host_key LIKE ?1",
                ["%.example.test"],
                |row| row.get(0),
            )
            .expect("query cookies");
        assert_eq!(count, 40, "{options:?} reads every fixture row");
    }
}

/// The hardened connection cannot change the file or reach another one.
#[test]
fn test_hardened_connection_cannot_write() {
    let mut log = TestLog::new("test_hardened_connection_cannot_write");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 5);
    let before = std::fs::read(&path).expect("read fixture bytes");

    let conn = open_foreign_sqlite(&path, ForeignOpenOptions::new()).expect("hardened open");

    let insert = conn
        .execute(
            "INSERT INTO cookies (creation_utc, host_key, name) VALUES (1, '.x.test', 'n')",
            [],
        )
        .expect_err("an insert must fail");
    log.record(format!("insert: {insert}"));
    assert_eq!(
        sqlite_error_code(&insert),
        Some(ErrorCode::ReadOnly),
        "{insert}"
    );

    let ddl = conn
        .execute_batch("CREATE TABLE planted (a)")
        .expect_err("a schema change must fail");
    log.record(format!("ddl: {ddl}"));
    assert_eq!(sqlite_error_code(&ddl), Some(ErrorCode::ReadOnly), "{ddl}");

    // ATTACH is disabled outright, so the connection cannot open a second,
    // writable file (or run `sqlcipher_export` into one).
    let attached = dir.path().join("attached.sqlite");
    Connection::open(&attached)
        .and_then(|other| other.execute_batch("CREATE TABLE other (a)"))
        .expect("create a second, writable database");
    let attach = conn
        .execute(
            "ATTACH DATABASE ?1 AS planted",
            [attached.to_string_lossy()],
        )
        .expect_err("ATTACH must fail");
    log.record(format!("attach: {attach}"));
    assert!(
        attach.to_string().contains("too many attached databases"),
        "ATTACH must be refused by the attach limit: {attach}"
    );

    // The control shows the same ATTACH works without the hardening, so the
    // refusal above is the attach limit.
    let control = open_unhardened(&path);
    control
        .execute(
            "ATTACH DATABASE ?1 AS planted",
            [attached.to_string_lossy()],
        )
        .expect("control: an unhardened connection may attach");
    drop(control);

    // Planting a schema row directly needs `writable_schema`, which defensive
    // mode neutralises; on a read-only file the write fails either way.
    conn.execute_batch("PRAGMA writable_schema = ON").expect("pragma is accepted");
    let planted = conn
        .execute(
            "INSERT INTO sqlite_schema VALUES ('table', 'planted', 'planted', 0, 'CREATE TABLE planted(a)')",
            [],
        )
        .expect_err("a direct schema write must fail");
    log.record(format!("schema write: {planted}"));
    drop(conn);

    let after = std::fs::read(&path).expect("read fixture bytes again");
    assert!(
        before == after,
        "the foreign file must be byte-identical after the attempts"
    );
}

/// A planted view that calls `sqlcipher_export()` (registered by the engine
/// without the innocuous flag, and able to write a whole database into an
/// attached file) is refused under `trusted_schema = OFF`. The unhardened
/// control compiles the same view, which proves the refusal is the hardening.
#[test]
fn test_trusted_schema_off_blocks_view_calling_unsafe_function() {
    let mut log = TestLog::new("test_trusted_schema_off_blocks_view_calling_unsafe_function");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 3);
    {
        let conn = Connection::open(&path).expect("reopen fixture to plant the view");
        conn.execute_batch(
            "CREATE VIEW planted_view AS
             SELECT host_key, sqlcipher_export('planted') AS exported FROM cookies",
        )
        .expect("plant a view that calls sqlcipher_export");
    }

    let control = open_unhardened(&path);
    control
        .prepare("SELECT * FROM planted_view")
        .expect("control: an unhardened connection compiles the planted view");
    drop(control);

    let conn = open_foreign_sqlite(&path, ForeignOpenOptions::new())
        .expect("the file itself is structurally valid");
    let error = conn
        .prepare("SELECT * FROM planted_view")
        .map(drop)
        .expect_err("trusted_schema = OFF must refuse the planted view");
    log.record(format!("planted view: {error}"));
    assert!(
        error.to_string().contains("unsafe use of sqlcipher_export"),
        "unexpected error: {error}"
    );
    // The legitimate table is still readable on the same connection.
    let count: i64 = conn
        .query_row("SELECT count(*) FROM cookies", [], |row| row.get(0))
        .expect("count");
    assert_eq!(count, 3);
}

/// Overwrite the page header of one leaf page of `cookies` with an invalid
/// b-tree page type; return the page number.
fn corrupt_one_cookies_leaf_page(path: &Path) -> i64 {
    let (page_size, leaf_page): (i64, i64) = {
        let conn = Connection::open(path).expect("open fixture to find a leaf page");
        let page_size = pragma_i64(&conn, "page_size");
        // `dbstat` (https://www.sqlite.org/dbstat.html) maps the table's pages.
        let leaf_page = conn
            .query_row(
                "SELECT pageno FROM dbstat WHERE name = 'cookies' AND pagetype = 'leaf'
                 ORDER BY pageno DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("find a leaf page of cookies");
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

/// One corrupted leaf page: an unhardened connection opens the file and reads
/// its schema without noticing, the hardened open rejects it in `quick_check`,
/// and a polling open (no whole-file scan) turns the corrupt page into a
/// query error instead of returning data from it.
#[test]
fn test_quick_check_rejects_page_corrupted_file() {
    let mut log = TestLog::new("test_quick_check_rejects_page_corrupted_file");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 400);
    let leaf_page = corrupt_one_cookies_leaf_page(&path);
    log.record(format!("corrupted leaf page {leaf_page}"));

    let control = open_unhardened(&path);
    let tables: i64 = control
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .expect("control: the corrupted file opens and its schema reads");
    assert_eq!(tables, 1);
    drop(control);

    let error = open_foreign_sqlite(&path, ForeignOpenOptions::new())
        .expect_err("quick_check must reject the corrupted file");
    log.record(format!("hardened open: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "expected an integrity-check failure, got {error}"
    );

    let polling = open_foreign_sqlite(&path, ForeignOpenOptions::new().polling())
        .expect("a polling open skips the whole-file scan");
    let scan = polling.query_row(
        "SELECT count(*), max(length(value)) FROM cookies",
        [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    );
    log.record(format!("polling scan: {scan:?}"));
    let scan_error = scan.expect_err("reading the corrupt page must fail");
    assert_eq!(
        sqlite_error_code(&scan_error),
        Some(ErrorCode::DatabaseCorrupt),
        "{scan_error}"
    );
}

/// A file that is not a SQLite database at all is rejected.
#[test]
fn test_hardened_open_rejects_non_database_file() {
    let mut log = TestLog::new("test_hardened_open_rejects_non_database_file");
    let dir = temp_dir();
    let path = dir.path().join("Cookies");
    std::fs::write(
        &path,
        b"not a database, only invented filler bytes ".repeat(200),
    )
    .expect("write non-database file");

    for options in [
        ForeignOpenOptions::new(),
        ForeignOpenOptions::new().immutable(),
    ] {
        let error = open_foreign_sqlite(&path, options).expect_err("must be rejected");
        log.record(format!("{options:?}: {error}"));
        assert!(
            matches!(error, ForeignSqliteError::IntegrityCheckFailed { .. }),
            "{options:?}: {error}"
        );
    }
}

/// `PrivateSnapshot` hands a library a validated private copy, and refuses a
/// store whose `cookies` is a view rather than a table.
#[test]
fn test_private_snapshot_validates_copy_and_refuses_view_masquerade() {
    let mut log = TestLog::new("test_private_snapshot_validates_copy");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 4);

    let snapshot = PrivateSnapshot::validated_copy(&path, "cookies").expect("valid store copies");
    let copy = snapshot.path().to_path_buf();
    assert_ne!(copy, path, "the snapshot is a different file");
    assert_eq!(
        std::fs::read(&copy).expect("read copy"),
        std::fs::read(&path).expect("read original"),
        "the snapshot holds the same bytes"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let parent = copy.parent().expect("copy has a parent");
        let mode = std::fs::metadata(parent).expect("stat snapshot dir").permissions().mode();
        assert_eq!(
            mode & 0o077,
            0,
            "the snapshot directory is private (mode {mode:o})"
        );
    }
    drop(snapshot);
    assert!(
        !copy.exists(),
        "the copy is removed when the snapshot is dropped"
    );

    let masquerade = dir.path().join("masquerade");
    std::fs::create_dir(&masquerade).expect("create masquerade dir");
    let masquerade_path = masquerade.join("Cookies");
    {
        let conn = Connection::open(&masquerade_path).expect("create masquerade store");
        conn.execute_batch(
            "CREATE TABLE real_rows (host_key TEXT, name TEXT);
             CREATE VIEW cookies AS SELECT host_key, name FROM real_rows",
        )
        .expect("create a view named cookies");
    }
    let error = PrivateSnapshot::validated_copy(&masquerade_path, "cookies")
        .expect_err("a view named cookies must be refused");
    log.record(format!("masquerade: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::MissingTable { .. }),
        "{error}"
    );
}

/// `PrivateSnapshot` refuses a store whose `cookies` is a virtual table. In
/// `sqlite_schema` a virtual table has `type = 'table'`, like a plain one (the
/// control below shows it), so a check on `sqlite_schema` alone would have
/// handed the library a store whose reads run a virtual-table module in its
/// unhardened connection.
#[test]
fn test_private_snapshot_refuses_virtual_table_masquerade() {
    let mut log = TestLog::new("test_private_snapshot_refuses_virtual_table_masquerade");
    let dir = temp_dir();
    let path = dir.path().join("Cookies");
    {
        let conn = Connection::open(&path).expect("create virtual-table store");
        conn.execute_batch(
            "CREATE VIRTUAL TABLE cookies USING fts5(host_key, name);
             INSERT INTO cookies VALUES ('.example.test', 'invented');",
        )
        .expect("create an FTS5 table named cookies");
        let schema_type: String = conn
            .query_row(
                "SELECT type FROM sqlite_schema WHERE name = 'cookies'",
                [],
                |row| row.get(0),
            )
            .expect("control: read the schema row");
        assert_eq!(
            schema_type, "table",
            "control: sqlite_schema reports a virtual table as a table"
        );
    }

    let error = PrivateSnapshot::validated_copy(&path, "cookies")
        .expect_err("a virtual table named cookies must be refused");
    log.record(format!("virtual table: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::MissingTable { .. }),
        "{error}"
    );
}

/// Add a `bulk` table of `rows` invented rows beside `cookies`, the shape of a
/// store whose reader needs only a small table of a large file (Cursor's
/// `ItemTable` in a `state.vscdb` dominated by chat state).
fn add_bulk_table(path: &Path, rows: usize) {
    let conn = Connection::open(path).expect("open fixture to add bulk");
    conn.execute_batch("CREATE TABLE bulk (key TEXT UNIQUE, value BLOB)")
        .expect("create bulk table");
    let mut insert = conn
        .prepare("INSERT INTO bulk (key, value) VALUES (?1, ?2)")
        .expect("prepare bulk insert");
    for index in 0..rows {
        insert
            .execute(rusqlite::params![
                format!("invented-bulk-{index:06}"),
                "y".repeat(900)
            ])
            .expect("insert bulk row");
    }
}

/// Overwrite the page header of the last leaf page of `table`.
fn corrupt_one_leaf_page(path: &Path, table: &str) -> i64 {
    let (page_size, leaf_page): (i64, i64) = {
        let conn = Connection::open(path).expect("open fixture to find a leaf page");
        let page_size = pragma_i64(&conn, "page_size");
        let leaf_page = conn
            .query_row(
                "SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = 'leaf'
                 ORDER BY pageno DESC LIMIT 1",
                [table],
                |row| row.get(0),
            )
            .expect("find a leaf page");
        (page_size, leaf_page)
    };
    let mut bytes = std::fs::read(path).expect("read fixture");
    let offset = usize::try_from((leaf_page - 1) * page_size).expect("offset fits usize");
    // https://www.sqlite.org/fileformat.html#b_tree_pages
    bytes[offset] = 0xEE;
    std::fs::write(path, bytes).expect("write corrupted fixture");
    leaf_page
}

/// The bounded scan (`IntegrityScan::QuickCheckTables`) verifies exactly the
/// tables the reader queries. A corrupt page in another table is not read:
/// the whole-file scan refuses the store (the control), the bounded scan
/// opens it and the named table reads. A corrupt page in the named table is
/// refused like the whole-file scan refuses it.
#[test]
fn test_bounded_quick_check_verifies_the_named_tables_only() {
    let mut log = TestLog::new("test_bounded_quick_check_verifies_the_named_tables_only");
    let dir = temp_dir();
    let bounded = ForeignOpenOptions::new().checking_tables(&["cookies"]);

    let other_corrupt = dir.path().join("other");
    std::fs::create_dir(&other_corrupt).expect("dir");
    let path = write_cookie_fixture(&other_corrupt, 400);
    add_bulk_table(&path, 300);
    let page = corrupt_one_leaf_page(&path, "bulk");
    log.record(format!("corrupted bulk leaf page {page}"));
    let whole = open_foreign_sqlite(&path, ForeignOpenOptions::new())
        .expect_err("control: the whole-file scan refuses the corrupt bulk page");
    assert!(
        matches!(whole, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "{whole}"
    );
    // An empty list checks the whole file instead of nothing.
    let empty = open_foreign_sqlite(&path, ForeignOpenOptions::new().checking_tables(&[]))
        .expect_err("an empty table list must fall back to the whole-file scan");
    assert!(
        matches!(empty, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "{empty}"
    );
    let conn = open_foreign_sqlite(&path, bounded).expect("the bounded scan skips bulk");
    assert_eq!(
        conn.query_row("SELECT count(*) FROM cookies", [], |row| row
            .get::<_, i64>(0))
            .expect("read cookies"),
        400
    );
    drop(conn);

    let own_corrupt = dir.path().join("own");
    std::fs::create_dir(&own_corrupt).expect("dir");
    let path = write_cookie_fixture(&own_corrupt, 400);
    add_bulk_table(&path, 300);
    let page = corrupt_one_leaf_page(&path, "cookies");
    log.record(format!("corrupted cookies leaf page {page}"));
    let error = open_foreign_sqlite(&path, bounded)
        .expect_err("the bounded scan must refuse a corrupt page in its table");
    log.record(format!("bounded, own table corrupt: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "{error}"
    );
}

/// The bounded scan cannot be emptied by a view or virtual table posing under
/// the checked name (a view's `quick_check` checks nothing), and it refuses a
/// file that is not a database.
#[test]
fn test_bounded_quick_check_refuses_masquerade_and_non_database() {
    let mut log = TestLog::new("test_bounded_quick_check_refuses_masquerade_and_non_database");
    let dir = temp_dir();
    let bounded = ForeignOpenOptions::new().checking_tables(&["cookies"]);

    let view = dir.path().join("view.sqlite");
    Connection::open(&view)
        .and_then(|conn| {
            conn.execute_batch(
                "CREATE TABLE bulk (host_key TEXT, name TEXT);
                 CREATE VIEW cookies AS SELECT host_key, name FROM bulk;",
            )
        })
        .expect("create a view named cookies");
    let error = open_foreign_sqlite(&view, bounded).expect_err("a view must be refused");
    log.record(format!("view: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::MissingTable { .. }),
        "{error}"
    );

    let virtual_table = dir.path().join("virtual.sqlite");
    Connection::open(&virtual_table)
        .and_then(|conn| conn.execute_batch("CREATE VIRTUAL TABLE cookies USING fts5(host_key)"))
        .expect("create a virtual table named cookies");
    let error =
        open_foreign_sqlite(&virtual_table, bounded).expect_err("a virtual table must be refused");
    log.record(format!("virtual table: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::MissingTable { .. }),
        "{error}"
    );

    let not_a_database = dir.path().join("not-a-database");
    std::fs::write(&not_a_database, b"invented filler bytes ".repeat(300))
        .expect("write non-database file");
    let error = open_foreign_sqlite(&not_a_database, bounded).expect_err("must be refused");
    log.record(format!("non-database: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "{error}"
    );
}

/// Read the SQLite varint at `bytes[at..]`; return its value and length.
/// <https://www.sqlite.org/fileformat.html#varint>
fn read_varint(bytes: &[u8], at: usize) -> (u64, usize) {
    let mut value = 0u64;
    for index in 0..9 {
        let byte = bytes[at + index];
        if index == 8 {
            return ((value << 8) | u64::from(byte), 9);
        }
        value = (value << 7) | u64::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            return (value, index + 1);
        }
    }
    unreachable!("a varint is at most nine bytes")
}

/// Swap the rowids of the first two cells of page 1, the root (and here the
/// only) page of the schema table. Every schema row still parses and the
/// schema still loads, because loading reads the rows in any order; only an
/// integrity check of the schema b-tree notices that its keys are out of
/// order. <https://www.sqlite.org/fileformat.html#b_tree_pages>
fn swap_first_two_schema_rowids(path: &Path) {
    let mut bytes = std::fs::read(path).expect("read fixture");
    // Page 1's b-tree header follows the 100-byte database header.
    assert_eq!(
        bytes[100], 0x0D,
        "premise: the schema fits in one leaf page"
    );
    let cells = u16::from_be_bytes([bytes[103], bytes[104]]);
    assert!(cells >= 2, "premise: the schema has at least two rows");
    let rowid_at = |bytes: &[u8], cell: usize| -> usize {
        let pointer = 108 + 2 * cell;
        let offset = usize::from(u16::from_be_bytes([bytes[pointer], bytes[pointer + 1]]));
        let (_, payload_len) = read_varint(bytes, offset);
        offset + payload_len
    };
    let first = rowid_at(&bytes, 0);
    let second = rowid_at(&bytes, 1);
    let (first_rowid, first_len) = read_varint(&bytes, first);
    let (second_rowid, second_len) = read_varint(&bytes, second);
    assert!(
        first_len == 1 && second_len == 1 && first_rowid < second_rowid,
        "premise: small ascending rowids ({first_rowid}, {second_rowid})"
    );
    bytes.swap(first, second);
    std::fs::write(path, bytes).expect("write corrupted fixture");
}

/// The bounded scan also checks the schema b-tree, which every statement on
/// the connection parses. With the schema's keys out of order the store still
/// opens and reads without a scan (the corruption is invisible to reading,
/// the negative control) and the whole-file scan refuses it; the bounded scan
/// refuses it too, although its corruption lies in no named table.
#[test]
fn test_bounded_quick_check_checks_the_schema_table() {
    let mut log = TestLog::new("test_bounded_quick_check_checks_the_schema_table");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 50);
    add_bulk_table(&path, 20);
    swap_first_two_schema_rowids(&path);

    let unscanned = open_foreign_sqlite(&path, ForeignOpenOptions::new().polling())
        .expect("control: without a scan the corrupt schema opens");
    assert_eq!(
        unscanned
            .query_row("SELECT count(*) FROM cookies", [], |row| row
                .get::<_, i64>(0))
            .expect("control: the named table reads"),
        50
    );
    drop(unscanned);
    let whole = open_foreign_sqlite(&path, ForeignOpenOptions::new())
        .expect_err("control: the whole-file scan refuses the schema b-tree");
    log.record(format!("whole-file: {whole}"));
    assert!(
        matches!(whole, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "{whole}"
    );

    let error = open_foreign_sqlite(
        &path,
        ForeignOpenOptions::new().checking_tables(&["cookies"]),
    )
    .expect_err("the bounded scan must check the schema b-tree");
    log.record(format!("bounded: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::IntegrityCheckFailed { .. }),
        "{error}"
    );
}

/// `IntegrityScan::QuickCheckOncePerFileState`: a file that passed the scan in
/// this process is not scanned again while its device, inode, length and
/// modification time are the same, and is scanned again once one changes; a
/// failed scan is never remembered. The proof that the second open skipped
/// the scan is a page corrupted in place with the modification time put back,
/// which the default scan refuses (the negative control) and the remembered
/// pass lets through. That blind spot is the documented trade: only a writer
/// that sets the time back can produce it.
#[test]
fn test_a_file_that_passed_the_scan_is_scanned_again_only_once_it_changes() {
    let mut log = TestLog::new("test_scan_once_per_file_state");
    let dir = temp_dir();
    let path = write_cookie_fixture(dir.path(), 400);
    let once = ForeignOpenOptions::new().checked_once_while_unchanged();
    drop(open_foreign_sqlite(&path, once).expect("a valid file passes the scan"));

    let modified = std::fs::metadata(&path).expect("metadata").modified().expect("mtime");
    let set_modified = |time: std::time::SystemTime| {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(time))
            .expect("set the modification time");
    };
    let leaf_page = corrupt_one_cookies_leaf_page(&path);
    set_modified(modified);
    log.record(format!(
        "corrupted leaf page {leaf_page}, modification time kept"
    ));

    assert!(
        matches!(
            open_foreign_sqlite(&path, ForeignOpenOptions::new()),
            Err(ForeignSqliteError::IntegrityCheckFailed { .. })
        ),
        "negative control: the default open scans and refuses the corrupt page"
    );
    open_foreign_sqlite(&path, once).expect("the unchanged file is not scanned again");

    set_modified(modified + std::time::Duration::from_secs(1));
    for attempt in 1..=2 {
        assert!(
            matches!(
                open_foreign_sqlite(&path, once),
                Err(ForeignSqliteError::IntegrityCheckFailed { .. })
            ),
            "attempt {attempt}: a changed file is scanned again, and a failure is not remembered"
        );
    }
}
