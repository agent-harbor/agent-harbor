// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded fetches from the SQLite stores an agent writes (SEC-681).
//!
//! Cursor, Goose, OpenCode, ZCode, Zed and AntiGravity (`agy`) keep their
//! sessions in SQLite databases the agent writes, and their watchers read
//! them outside the agent's sandbox, in the process that records the
//! session. One SQLite value can hold up to a gigabyte (`SQLITE_MAX_LENGTH`,
//! <https://www.sqlite.org/limits.html#max_length>), and selecting it
//! materialises all of it: SQLite loads every column a query returns when
//! the row is stepped, before the watcher looks at it. So a watcher never
//! selects a store's record column (a message's JSON, a step's protobuf, a
//! thread's compressed document) bare. It selects the row's `rowid` and
//! `typeof(column)` (which SQLite answers from the record's header, without
//! reading the value), and fetches the value with a [`CappedValueReader`],
//! which learns its length before it reads a byte of it, and reads it only
//! when it is at most the cap: an over-cap value is
//! [`StoreValue::OverCap`], skipped and counted as a failed entry, as a
//! JSONL line past the per-line maximum is.
//!
//! **Why not `length(column)` in the query.** The SQLite the crate links is
//! SQLCipher 4.5.3, SQLite 3.39.4 (`ah-local-db` builds `libsqlite3-sys`
//! with `bundled-sqlcipher`, and features unify). There `length(X)` skips a
//! value's content only for a BLOB: for TEXT it reads the value whole, to
//! count its characters, and a store's JSON columns are TEXT. `octet_length`,
//! which would not, came in 3.43.0. The incremental BLOB I/O interface
//! (`sqlite3_blob_open`, <https://www.sqlite.org/c3ref/blob_open.html>)
//! opens a TEXT or a BLOB value without reading it (it steps to the row and
//! reads only the record's header) and says its size in bytes
//! (`sqlite3_blob_bytes`), and a value read through it is read in the
//! caller's buffer, never in SQLite's.
//!
//! [`limit_value_length`] is the backstop: the connection refuses
//! (`SQLITE_TOOBIG`) to load any value longer than a record, wherever a query
//! would load it (a key compared in a `WHERE`, a sort key, a short field
//! selected bare), so a value no reader guards fails the query instead of
//! being read.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use rusqlite::blob::Blob;
use rusqlite::limits::Limit;
use rusqlite::{Connection, DatabaseName};

use super::{EntryParseFailures, JsonlFramingLimits, check_parse_cost};

/// The longest value a watcher fetches from an agent's store as a record
/// (a message, a part, a step, a thread, a blob of a conversation's
/// graph): the per-line maximum of the JSONL framing
/// ([`JsonlFramingLimits::max_line_bytes`], 32 MiB), which bounds a record
/// however it is stored.
pub const MAX_RECORD_VALUE_BYTES: u64 = JsonlFramingLimits::SESSION_WATCHERS.max_line_bytes as u64;

/// The longest value a watcher's connection to an agent's store loads at
/// all ([`limit_value_length`]): one record. A record column is read
/// through a [`CappedValueReader`], which this limit does not apply to; the
/// columns a query selects or compares bare are short fields (ids, paths,
/// roles, times), and a key of a gigabyte fails the query.
pub const MAX_LOADED_VALUE_BYTES: u64 = MAX_RECORD_VALUE_BYTES;

/// Make `conn`, a watcher's connection to an agent's store, refuse to load
/// any value longer than [`MAX_LOADED_VALUE_BYTES`]
/// (`sqlite3_limit(SQLITE_LIMIT_LENGTH)`,
/// <https://www.sqlite.org/c3ref/c_limit_attached.html#sqlitelimitlength>):
/// a query that would load one fails with `SQLITE_TOOBIG` before it
/// allocates it (`OP_Column`), and the watcher's poll fails
/// with it, without the memory.
pub fn limit_value_length(conn: &Connection) {
    let limit = i32::try_from(MAX_LOADED_VALUE_BYTES).unwrap_or(i32::MAX);
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, limit);
}

/// Open `path`, an agent's SQLite store, as
/// [`ah_foreign_sqlite::open_foreign_sqlite`] opens it, and
/// [`limit_value_length`] the connection, so that no query on it can load a
/// value longer than [`MAX_LOADED_VALUE_BYTES`] (SEC-681). The watchers'
/// and discovery's reads of a native store open it here: a query that
/// selects a column whole (a session's directory or title, a part's data)
/// then fails with `SQLITE_TOOBIG` on a hostile value rather than loading
/// it.
///
/// # Errors
///
/// The open's [`ah_foreign_sqlite::ForeignSqliteError`].
pub fn open_watched_store(
    path: &std::path::Path,
    options: ah_foreign_sqlite::ForeignOpenOptions,
) -> Result<Connection, ah_foreign_sqlite::ForeignSqliteError> {
    let conn = ah_foreign_sqlite::open_foreign_sqlite(path, options)?;
    limit_value_length(&conn);
    Ok(conn)
}

/// A store value fetched through a [`CappedValueReader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreValue {
    /// NULL, or a number: no record.
    Missing,
    /// The value's bytes (a TEXT value's in the database's encoding), at
    /// most the cap.
    Bytes(Vec<u8>),
    /// A value longer than the cap: its length. It was not read.
    OverCap(u64),
}

/// Reads one TEXT or BLOB column of a table, a row at a time by `rowid`,
/// only when the value is at most `cap` bytes long ([`StoreValue`]).
///
/// It keeps one incremental-BLOB handle open and moves it from row to row
/// (`sqlite3_blob_reopen`), so a scan does not compile a statement per row.
/// The table must be a rowid table of the store's `main` database: a view,
/// a virtual table or a `WITHOUT ROWID` table cannot be opened, and an
/// agent's store that declares its table so fails the read (bounded) rather
/// than reading anything else.
pub struct CappedValueReader<'conn> {
    conn: &'conn Connection,
    table: &'static str,
    column: &'static str,
    cap: u64,
    handle: Option<Blob<'conn>>,
}

impl fmt::Debug for CappedValueReader<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CappedValueReader")
            .field("table", &self.table)
            .field("column", &self.column)
            .field("cap", &self.cap)
            .finish_non_exhaustive()
    }
}

impl<'conn> CappedValueReader<'conn> {
    /// A reader of `table.column` of `conn`'s `main` database, capped at
    /// `cap` bytes.
    pub fn new(
        conn: &'conn Connection,
        table: &'static str,
        column: &'static str,
        cap: u64,
    ) -> Self {
        Self {
            conn,
            table,
            column,
            cap,
            handle: None,
        }
    }

    /// The cap, in bytes.
    pub fn cap(&self) -> u64 {
        self.cap
    }

    /// The value of the column at `rowid`, whose `typeof()` the caller
    /// selected beside the rowid: `"text"` or `"blob"` is opened, measured,
    /// and read when it is within the cap; anything else (`"null"`,
    /// `"integer"`, `"real"`) is [`StoreValue::Missing`], and is not opened.
    ///
    /// # Errors
    ///
    /// The row cannot be opened (it was deleted since the query read its
    /// `rowid`, or the table is not a rowid table) or read.
    pub fn read(&mut self, rowid: i64, value_type: &str) -> rusqlite::Result<StoreValue> {
        if !matches!(value_type, "text" | "blob") {
            return Ok(StoreValue::Missing);
        }
        let cap = self.cap;
        let blob = self.open_at(rowid)?;
        let len = blob.len();
        if len as u64 > cap {
            return Ok(StoreValue::OverCap(len as u64));
        }
        let mut bytes = vec![0_u8; len];
        let read = blob.read_at_exact(&mut bytes, 0);
        if let Err(error) = read {
            // A failed handle may be aborted (`sqlite3_blob_read`): open a
            // new one for the next row.
            self.handle = None;
            return Err(error);
        }
        Ok(StoreValue::Bytes(bytes))
    }

    /// The handle, at `rowid`: the open one moved there, or a new one.
    fn open_at(&mut self, rowid: i64) -> rusqlite::Result<&mut Blob<'conn>> {
        if let Some(mut blob) = self.handle.take() {
            // A reopen that fails (the row is gone, or holds no TEXT or
            // BLOB) aborts the handle; a new one is opened below and says
            // why.
            if blob.reopen(rowid).is_ok() {
                return Ok(self.handle.insert(blob));
            }
        }
        let blob = self.conn.blob_open(DatabaseName::Main, self.table, self.column, rowid, true)?;
        Ok(self.handle.insert(blob))
    }
}

/// The value of `table.column` at `rowid` in `conn`, of SQL type
/// `value_type` (the `typeof()` the caller selected beside the rowid), when
/// it is at most a record's length ([`MAX_RECORD_VALUE_BYTES`]): `None` when
/// it is NULL or a number, or longer, which is not read (logged). For a
/// reader that fetches one value where it would have selected it, and treats
/// a value it does not get as one the store does not hold.
///
/// # Errors
///
/// [`CappedValueReader::read`]'s.
pub fn read_capped(
    conn: &Connection,
    table: &'static str,
    column: &'static str,
    rowid: i64,
    value_type: &str,
) -> rusqlite::Result<Option<Vec<u8>>> {
    match CappedValueReader::new(conn, table, column, MAX_RECORD_VALUE_BYTES)
        .read(rowid, value_type)?
    {
        StoreValue::Bytes(bytes) => Ok(Some(bytes)),
        StoreValue::Missing => Ok(None),
        StoreValue::OverCap(bytes) => {
            tracing::debug!(
                table,
                column,
                rowid,
                bytes,
                "skipping a store value longer than a record"
            );
            Ok(None)
        }
    }
}

/// A store value a watcher did not fetch for being longer than its cap:
/// the failed entry it counts. It names the value and its size, never its
/// bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverCapValue {
    /// Which value: the store's table and column, and the row's key
    /// ([`short_key`]).
    pub what: String,
    /// The value's length.
    pub bytes: u64,
    /// The cap it is over.
    pub cap: u64,
}

impl OverCapValue {
    /// The value `what`, of `bytes`, over `cap`.
    pub fn new(what: impl Into<String>, bytes: u64, cap: u64) -> Self {
        Self {
            what: what.into(),
            bytes,
            cap,
        }
    }
}

impl fmt::Display for OverCapValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "skipping {}: {} bytes, more than the {} bytes a store value may hold",
            self.what, self.bytes, self.cap
        )
    }
}

impl std::error::Error for OverCapValue {}

/// `key` (a row's id, which the agent writes) for a message: its first 64
/// bytes, and an ellipsis when it is longer.
pub fn short_key(key: &str) -> String {
    const SHOWN: usize = 64;
    if key.len() <= SHOWN {
        return key.to_string();
    }
    let mut end = SHOWN;
    while !key.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &key[..end])
}

/// The skipped store values a watcher has counted, so that each is counted
/// once however many polls read past it (a live watcher reads a store's rows
/// again on every poll), and the counter it counts them in.
///
/// It remembers at most [`Self::MAX_REMEMBERED`] values: a store that holds
/// more skipped values than that has the ones past it counted again on
/// each poll. Memory stays bounded either way: an entry is a
/// [`short_key`]-sized name and a length.
#[derive(Debug)]
pub struct OverCapLedger {
    failures: Arc<EntryParseFailures>,
    watcher: &'static str,
    counted: HashSet<(String, u64)>,
}

impl OverCapLedger {
    /// How many skipped values a watcher remembers having counted: far more
    /// than a store holds by accident, and at most about 1 MiB of names.
    pub const MAX_REMEMBERED: usize = 4096;

    /// A ledger counting `watcher`'s skipped values in `failures` (the
    /// watcher's [`super::SessionFileWatcher::entry_parse_failures`]).
    pub fn new(failures: Arc<EntryParseFailures>, watcher: &'static str) -> Self {
        Self {
            failures,
            watcher,
            counted: HashSet::new(),
        }
    }

    /// The counter skipped values are counted in.
    pub fn failures(&self) -> &Arc<EntryParseFailures> {
        &self.failures
    }

    /// Count `value` as a failed entry, unless it was counted already.
    /// `true` when it was counted now.
    pub fn count(&mut self, value: &OverCapValue) -> bool {
        self.count_skipped(&value.what, value.bytes, value)
    }

    /// Count the value `what` of `bytes`, skipped for `reason`, unless it
    /// was counted already. `true` when it was counted now. A watcher that
    /// reads whole files counts a file it skips for its length or parse cost
    /// the same way, under a [`short_key`]-sized name: the file is met again
    /// on every pass over its directory.
    pub fn count_skipped(&mut self, what: &str, bytes: u64, reason: &dyn fmt::Display) -> bool {
        let key = (what.to_string(), bytes);
        if self.counted.contains(&key) {
            return false;
        }
        if self.counted.len() < Self::MAX_REMEMBERED {
            self.counted.insert(key);
        }
        self.failures.record(self.watcher, None, reason);
        true
    }

    /// The value at `rowid` of `reader`'s column, of SQL type `value_type`
    /// (the `typeof()` the caller selected), as a record a watcher decodes
    /// whole (a protobuf, a compressed document, a binary blob): its bytes,
    /// or `None` when it is NULL or a number, or longer than the reader's
    /// cap. An over-cap value is not read; it is counted once as a failed
    /// entry named `what()`.
    ///
    /// # Errors
    ///
    /// [`CappedValueReader::read`]'s.
    pub fn fetch(
        &mut self,
        reader: &mut CappedValueReader<'_>,
        rowid: i64,
        value_type: &str,
        what: impl FnOnce() -> String,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        self.fetch_checked(reader, rowid, value_type, what, |_| Ok(()))
    }

    /// [`Self::fetch`] for a JSON record: a value within the cap whose parse
    /// would cost more than the JSONL framing allows a line
    /// ([`check_parse_cost`], [`JsonlFramingLimits::max_parse_bytes`]) is
    /// skipped and counted too, unparsed.
    ///
    /// # Errors
    ///
    /// [`CappedValueReader::read`]'s.
    pub fn fetch_json(
        &mut self,
        reader: &mut CappedValueReader<'_>,
        rowid: i64,
        value_type: &str,
        what: impl FnOnce() -> String,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        self.fetch_checked(reader, rowid, value_type, what, |bytes| {
            check_parse_cost(bytes, &JsonlFramingLimits::SESSION_WATCHERS)
                .map_err(|costly| costly.to_string())
        })
    }

    /// [`Self::fetch`], skipping and counting a value `check` refuses too.
    fn fetch_checked(
        &mut self,
        reader: &mut CappedValueReader<'_>,
        rowid: i64,
        value_type: &str,
        what: impl FnOnce() -> String,
        check: impl FnOnce(&[u8]) -> Result<(), String>,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        match reader.read(rowid, value_type)? {
            StoreValue::Missing => Ok(None),
            StoreValue::OverCap(bytes) => {
                self.count(&OverCapValue::new(what(), bytes, reader.cap()));
                Ok(None)
            }
            StoreValue::Bytes(bytes) => match check(&bytes) {
                Ok(()) => Ok(Some(bytes)),
                Err(refusal) => {
                    let what = what();
                    let reason = format!("skipping {what}: {refusal}");
                    self.count_skipped(&what, bytes.len() as u64, &reason);
                    Ok(None)
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A log file of its own for one test, under the crate's
    /// `target/test-logs`; the assertions name it on failure.
    fn test_log(name: &str) -> PathBuf {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/session-watchers-store-value-bounds");
        std::fs::create_dir_all(&directory).expect("create the test log directory");
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "store value bounds test log\n").expect("create the test log");
        path
    }

    /// A capped reader reads a TEXT or BLOB value within its cap, withholds
    /// one past it (TEXT and BLOB alike), and reads NULLs and numbers as
    /// missing, row after row through one handle.
    #[test]
    #[serial_test::parallel(env)]
    fn a_capped_reader_withholds_only_a_value_over_its_cap() {
        let log = test_log("capped-reader");
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(
            "CREATE TABLE t (k INTEGER PRIMARY KEY, v);
             INSERT INTO t VALUES (1, 'four'), (2, 'fivee'), (3, NULL),
                                  (4, x'00010203'), (5, zeroblob(5)), (6, 42), (7, 'abc');",
        )
        .expect("fixture");
        let mut reader = CappedValueReader::new(&conn, "t", "v", 4);
        let mut stmt = conn.prepare("SELECT rowid, typeof(v) FROM t ORDER BY k").expect("prepare");
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        let values: Vec<StoreValue> = rows
            .iter()
            .map(|(rowid, value_type)| reader.read(*rowid, value_type).expect("read"))
            .collect();
        std::fs::write(&log, format!("{values:?}\n")).expect("log");
        assert_eq!(
            values,
            vec![
                StoreValue::Bytes(b"four".to_vec()),
                StoreValue::OverCap(5),
                StoreValue::Missing,
                StoreValue::Bytes(vec![0, 1, 2, 3]),
                StoreValue::OverCap(5),
                StoreValue::Missing,
                StoreValue::Bytes(b"abc".to_vec()),
            ],
            "log={}",
            log.display()
        );
    }

    /// A value of 160 MiB is measured without being read: the read takes no
    /// more memory than SQLite's pages. And the connection limit refuses to
    /// load it when a query selects it bare.
    #[test]
    #[serial_test::parallel(env)]
    fn a_huge_value_is_measured_without_being_read() {
        let log = test_log("huge-value");
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("store.db");
        let conn = Connection::open(&path).expect("open");
        // Cheap to write: a zeroblob is never held in memory when every
        // column after it stores no bytes (here, none).
        let huge: i64 = 160 << 20;
        conn.execute_batch("CREATE TABLE t (k INTEGER PRIMARY KEY, w TEXT, v BLOB)")
            .expect("schema");
        conn.execute("INSERT INTO t VALUES (1, 'x', zeroblob(?1))", [huge])
            .expect("a huge blob");
        drop(conn);

        let conn = Connection::open(&path).expect("reopen");
        limit_value_length(&conn);
        let (rowid, value_type, w): (i64, String, String) = conn
            .query_row("SELECT rowid, typeof(v), w FROM t", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("the row's short fields read");
        let value = CappedValueReader::new(&conn, "t", "v", MAX_RECORD_VALUE_BYTES)
            .read(rowid, &value_type)
            .expect("the capped read");
        std::fs::write(&log, format!("type={value_type} value={value:?}\n")).expect("log");
        assert_eq!(
            value,
            StoreValue::OverCap(huge as u64),
            "log={}",
            log.display()
        );
        assert_eq!(w, "x");

        let bare = conn.query_row("SELECT v FROM t", [], |row| row.get::<_, Vec<u8>>(0));
        assert!(
            matches!(
                bare,
                Err(rusqlite::Error::SqliteFailure(ref error, _))
                    if error.code == rusqlite::ErrorCode::TooBig
            ),
            "the connection refuses to load the value: {bare:?}; log={}",
            log.display()
        );
    }

    /// A view is not read through: the reader cannot open one, so a store
    /// that declares a record table as a view (to make SQLite build a value
    /// of a gigabyte when it is read) fails the read.
    #[test]
    #[serial_test::parallel(env)]
    fn a_view_is_not_opened() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(
            "CREATE TABLE base (k INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO base VALUES (1, 'x');
             CREATE VIEW t AS SELECT k, v FROM base;",
        )
        .expect("fixture");
        let read = CappedValueReader::new(&conn, "t", "v", 16).read(1, "text");
        assert!(read.is_err(), "a view is refused: {read:?}");
    }

    /// Each over-cap value is counted once, however often it is met, and a
    /// long key is shortened.
    #[test]
    #[serial_test::parallel(env)]
    fn an_over_cap_value_is_counted_once() {
        let failures = EntryParseFailures::new();
        failures.set_quiet(true);
        let mut ledger = OverCapLedger::new(Arc::clone(&failures), "test");
        let value = OverCapValue::new("t.v of row 1", 10, 4);
        assert!(ledger.count(&value));
        assert!(!ledger.count(&value));
        assert!(ledger.count(&OverCapValue::new("t.v of row 1", 11, 4)));
        assert_eq!(failures.count(), 2);
        assert_eq!(short_key("abc"), "abc");
        assert_eq!(short_key(&"é".repeat(40)).chars().count(), 33);
    }
}
