// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ForeignOpenMode::NoSideFiles`: a read of a third-party agent's store
//! leaves its directory exactly as it was.
//!
//! A read-only connection to a WAL-mode database creates the `-wal` and
//! `-shm` files when they are missing and writes the WAL index into an
//! existing `-shm` (<https://www.sqlite.org/wal.html#readonly>). A survey of
//! the Cursor CLI stores on m4 did exactly that to 12 of them (FSA2m class
//! M6). These tests drive the real linked engine (SQLCipher 4.5.3, see this
//! crate's `Cargo.toml`) over every state a store's directory can be in:
//!
//! - closed (no `-wal`): an immutable snapshot, nothing created;
//! - an empty `-wal` and `-shm` left behind (the m4 state): read through the
//!   `-shm` without writing it;
//! - a `-wal` alone: an immutable snapshot, no `-shm` created;
//! - a live writer with committed frames only in the `-wal`: the frames are
//!   read, and no byte of the database, the `-wal` or the `-shm` changes;
//! - a writer that stopped without closing (`-wal` frames, stale `-shm`):
//!   the frames are read, nothing written;
//! - a `-wal` with frames but no `-shm`: a snapshot of the main file (the
//!   documented trade-off), nothing created;
//! - a rollback-journal database: a plain read-only open, nothing created.
//!
//! The live writer runs in a child process, as a running agent does: SQLite
//! shares one `-shm` mapping between the connections of a process.
//!
//! The plain `ForeignOpenMode::ReadOnly` open is the negative control: it
//! creates or writes the side files in the first three states, which shows
//! each test exercises the failure. Every fixture is invented.

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use rusqlite::Connection;
use test_log::TestLog;

/// Every file in `dir`, by name, with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("list the store directory")
        .map(|entry| {
            let entry = entry.expect("directory entry");
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).expect("read a store file"),
            )
        })
        .collect()
}

/// A summary of `files` for the log: names and sizes, never content.
fn describe(files: &BTreeMap<String, Vec<u8>>) -> String {
    files
        .iter()
        .map(|(name, bytes)| format!("{name}={}", bytes.len()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Create `<dir>/store.db`, a closed database in `journal_mode` holding one
/// row. A closed WAL database has no `-wal` or `-shm` file.
fn write_store(dir: &Path, journal_mode: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create the store directory");
    let path = dir.join("store.db");
    let connection = Connection::open(&path).expect("create the store");
    connection
        .query_row(&format!("PRAGMA journal_mode={journal_mode}"), [], |_| {
            Ok(())
        })
        .expect("set the journal mode");
    connection
        .execute_batch("CREATE TABLE items (value TEXT); INSERT INTO items VALUES ('first');")
        .expect("fill the store");
    drop(connection);
    assert_eq!(
        snapshot(dir).keys().cloned().collect::<Vec<_>>(),
        ["store.db"],
        "a closed store has no side files"
    );
    path
}

/// A writer that keeps its connection open with a committed row that is
/// only in the `-wal` (automatic checkpoints off), as a running agent's is.
fn live_writer(path: &Path) -> Connection {
    let writer = Connection::open(path).expect("the writer's connection");
    writer
        .query_row("PRAGMA wal_autocheckpoint=0", [], |_| Ok(()))
        .expect("turn off automatic checkpoints");
    writer
        .execute("INSERT INTO items VALUES ('second')", [])
        .expect("commit a row into the WAL");
    writer
}

/// The environment variable that turns [`writer_process`] into the writer
/// of the store it names.
const WRITER_STORE_VARIABLE: &str = "AH_FOREIGN_SQLITE_TEST_WRITER_STORE";

/// What [`writer_process`] prints once its row is committed.
const WRITER_READY: &str = "writer-ready";

/// [`live_writer`] in a child process, running until its stdin closes.
///
/// SQLite shares one `-shm` mapping between the connections of a process
/// (the unix VFS keeps one shared-memory node per file), so a writer in the
/// reader's own process would hand the reader its writable mapping. A
/// running agent is another process; so is this writer. It is this test
/// binary, re-run as the [`writer_process`] test.
struct WriterProcess {
    child: std::process::Child,
}

impl WriterProcess {
    fn start(path: &Path) -> Self {
        use std::io::BufRead as _;
        let mut child =
            std::process::Command::new(std::env::current_exe().expect("the test binary's path"))
                .args([
                    "writer_process",
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(WRITER_STORE_VARIABLE, path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("start the writer process");
        let stdout = child.stdout.take().expect("the writer's stdout");
        let ready = std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            // libtest prints the test's name on the same line first.
            .any(|line| line.ends_with(WRITER_READY));
        assert!(ready, "the writer process committed its row");
        Self { child }
    }
}

impl Drop for WriterProcess {
    fn drop(&mut self) {
        // Closing stdin ends the writer; it closes its connection cleanly.
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

/// The writer of [`WriterProcess`]; without its variable, it does nothing.
#[test]
fn writer_process() {
    use std::io::{Read as _, Write as _};
    let Some(path) = std::env::var_os(WRITER_STORE_VARIABLE) else {
        return;
    };
    let writer = live_writer(Path::new(&path));
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{WRITER_READY}").expect("announce the row");
    stdout.flush().expect("flush the announcement");
    let mut rest = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut rest);
    drop(writer);
}

/// How many rows a `NoSideFiles` read sees, closing the connection.
fn rows_without_side_files(path: &Path, log: &mut TestLog) -> i64 {
    let connection = open_foreign_sqlite(path, ForeignOpenOptions::new().without_side_files())
        .expect("the store opens without side files");
    let trusted_schema: i64 = connection
        .pragma_query_value(None, "trusted_schema", |row| row.get(0))
        .expect("read trusted_schema");
    assert_eq!(trusted_schema, 0, "the connection is still hardened");
    let rows = connection
        .query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
        .expect("count the rows");
    drop(connection);
    log.record(format!("no-side-files read: {rows} rows"));
    rows
}

/// Read `path` without side files and assert that its directory is byte for
/// byte what it was, returning the rows read.
fn assert_read_leaves_directory_untouched(path: &Path, log: &mut TestLog) -> i64 {
    let dir = path.parent().expect("the store's directory");
    let before = snapshot(dir);
    log.record(format!("before: {}", describe(&before)));
    let rows = rows_without_side_files(path, log);
    let after = snapshot(dir);
    log.record(format!("after: {}", describe(&after)));
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "the read created or removed a file (log: {})",
        log.path().display()
    );
    for (name, bytes) in &before {
        assert!(
            after.get(name) == Some(bytes),
            "the read changed {name} (log: {})",
            log.path().display()
        );
    }
    rows
}

/// The plain read-only open, the negative control: the files beside the
/// store after it read.
fn files_after_plain_read_only(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let connection =
        open_foreign_sqlite(path, ForeignOpenOptions::new()).expect("plain read-only open");
    connection
        .query_row("SELECT COUNT(*) FROM items", [], |row| row.get::<_, i64>(0))
        .expect("plain read");
    drop(connection);
    snapshot(path.parent().expect("the store's directory"))
}

#[test]
fn test_a_closed_wal_store_is_read_without_creating_side_files() {
    let mut log = TestLog::new("no_side_files_closed");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_store(&dir.path().join("closed"), "WAL");
    assert_eq!(assert_read_leaves_directory_untouched(&path, &mut log), 1);

    // The control creates both side files beside the same store.
    let control = files_after_plain_read_only(&write_store(&dir.path().join("control"), "WAL"));
    log.record(format!("control: {}", describe(&control)));
    assert!(
        control.contains_key("store.db-wal") && control.contains_key("store.db-shm"),
        "a plain read-only open creates -wal and -shm: {}",
        describe(&control)
    );
}

#[test]
fn test_stray_empty_side_files_are_read_without_being_written() {
    let mut log = TestLog::new("no_side_files_stray");
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["stray", "control"] {
        let path = write_store(&dir.path().join(name), "WAL");
        std::fs::write(path.with_file_name("store.db-wal"), b"").expect("stray -wal");
        std::fs::write(path.with_file_name("store.db-shm"), b"").expect("stray -shm");
    }
    let path = dir.path().join("stray/store.db");
    assert_eq!(assert_read_leaves_directory_untouched(&path, &mut log), 1);

    // The control writes the WAL index into the empty `-shm`.
    let control = files_after_plain_read_only(&dir.path().join("control/store.db"));
    log.record(format!("control: {}", describe(&control)));
    assert!(
        control.get("store.db-shm").is_some_and(|shm| !shm.is_empty()),
        "a plain read-only open writes the -shm: {}",
        describe(&control)
    );
}

#[test]
fn test_a_wal_without_shm_is_read_without_creating_one() {
    let mut log = TestLog::new("no_side_files_wal_only");
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["wal-only", "control"] {
        let path = write_store(&dir.path().join(name), "WAL");
        std::fs::write(path.with_file_name("store.db-wal"), b"").expect("stray -wal");
    }
    let path = dir.path().join("wal-only/store.db");
    assert_eq!(assert_read_leaves_directory_untouched(&path, &mut log), 1);

    let control = files_after_plain_read_only(&dir.path().join("control/store.db"));
    log.record(format!("control: {}", describe(&control)));
    assert!(
        control.contains_key("store.db-shm"),
        "a plain read-only open creates the -shm: {}",
        describe(&control)
    );
}

#[test]
fn test_a_live_writers_wal_frames_are_read_and_nothing_is_written() {
    let mut log = TestLog::new("no_side_files_live_writer");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_store(&dir.path().join("live"), "WAL");
    let writer = WriterProcess::start(&path);
    // The writer's row is only in the `-wal`, so seeing it proves the WAL is
    // honoured; the snapshot comparison proves the `-shm` is not written.
    assert_eq!(assert_read_leaves_directory_untouched(&path, &mut log), 2);
    drop(writer);
}

#[test]
fn test_a_crashed_writers_wal_is_read_with_or_without_its_shm() {
    let mut log = TestLog::new("no_side_files_crashed_writer");
    let dir = tempfile::tempdir().expect("tempdir");
    let source = write_store(&dir.path().join("source"), "WAL");
    let writer = live_writer(&source);
    // Copies taken while the writer runs are the files a writer that died
    // leaves behind: the main file without the row, the row in the `-wal`.
    let crashed = dir.path().join("crashed");
    let no_shm = dir.path().join("no-shm");
    for (target, suffixes) in [
        (&crashed, &["", "-wal", "-shm"][..]),
        (&no_shm, &["", "-wal"][..]),
    ] {
        std::fs::create_dir_all(target).expect("create the copy's directory");
        for suffix in suffixes {
            let name = format!("store.db{suffix}");
            std::fs::copy(source.with_file_name(&name), target.join(&name))
                .expect("copy a store file");
        }
    }
    drop(writer);

    // With its `-shm`, the frames are read.
    assert_eq!(
        assert_read_leaves_directory_untouched(&crashed.join("store.db"), &mut log),
        2
    );
    // Without it, the main file is read as a snapshot: the documented
    // trade-off, since a `-shm` cannot be made without writing one.
    assert_eq!(
        assert_read_leaves_directory_untouched(&no_shm.join("store.db"), &mut log),
        1
    );
}

#[test]
fn test_a_rollback_journal_store_is_read_without_creating_files() {
    let mut log = TestLog::new("no_side_files_rollback_journal");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_store(&dir.path().join("delete-mode"), "DELETE");
    assert_eq!(assert_read_leaves_directory_untouched(&path, &mut log), 1);
}
