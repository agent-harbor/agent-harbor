// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Opening a SQLite database file that this process already has open must not
//! take away the locks its open connections hold on it
//! (issue `2026-11-21-a-test-daemons-database-reads-fail-with-sqlite-short-read-and-its-session-list-can-panic`).
//!
//! The daemon opens `daemon.sqlite` many times in one process (the REST
//! server's stores, the lease store, the hub database, ...), and each open
//! looked at the file's header to refuse an encrypted file it holds no key
//! for. That look opened the file with `std::fs::File` and closed it again. On
//! Unix the locks SQLite takes are POSIX advisory (`fcntl`) locks, which belong
//! to the process, not to the descriptor: closing *any* descriptor of the file
//! drops every lock the process holds on it
//! (<https://www.sqlite.org/howtocorrupt.html>, § 2.2 "Posix advisory locks
//! canceled by a separate thread doing close()"). A connection to a WAL
//! database keeps a shared lock on the database file for as long as it is
//! open; once that lock is gone, the next process that closes its last
//! connection gets the exclusive lock, takes itself for the last user, and
//! deletes the `-wal` and `-shm` files under the daemon's open connections
//! (<https://www.sqlite.org/walformat.html>, "Locks"). The daemon then reads a
//! wal-index nobody else writes (rows committed by `ah task create` stay
//! invisible to it), a connection it opens later pairs the new `-wal` with
//! the old index (`SQLITE_IOERR_SHORT_READ`), and the two logs checkpointed
//! into one file corrupt it (`SQLITE_CORRUPT`).
//!
//! No fake is involved: the database is a real migrated file, the second
//! opener is the real `Database::open` (and `open_sqlite_read_only`), and the
//! other process is a real child process (this test binary run again in a
//! child role) that opens the file with rusqlite, writes or reads, and closes
//! it, as `ah task create` and the end-to-end fixtures that read
//! `daemon.sqlite` do.

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_local_db::{Database, PoolConfig};
use ah_process_output::ReliableOutput as _;

/// The child role, when this test binary runs as the other process.
const CHILD_ROLE_ENV: &str = "AH_TEST_SQLITE_LOCK_CHILD_ROLE";
/// The database the child opens.
const CHILD_DB_ENV: &str = "AH_TEST_SQLITE_LOCK_CHILD_DB";
/// The value the `write` role inserts.
const CHILD_VALUE_ENV: &str = "AH_TEST_SQLITE_LOCK_CHILD_VALUE";
/// The marker before the child's answer; libtest's own output surrounds it.
const ANSWER: &str = "CHILD-ANSWER ";
/// The test the child runs as.
const CHILD_TEST: &str = "child_process_role";

/// The other process's side. A no-op in an ordinary test run; when the parent
/// runs this binary with [`CHILD_ROLE_ENV`] set, it acts on the database and
/// prints its answer:
///
/// - `lock`: whether some other process holds a lock that conflicts with an
///   exclusive lock on SQLite's shared-lock byte range of the database file
///   (`HELD`/`FREE`). SQLite takes its shared lock as a read lock on
///   `SHARED_FIRST..SHARED_FIRST + SHARED_SIZE` (`sqlite3.c`, "Locking in
///   unix"), so `F_GETLK` for a write lock on that range sees it.
/// - `write`: insert [`CHILD_VALUE_ENV`] and close; answers `DONE`.
/// - `values`: every value, in insertion order, comma separated.
/// - `integrity`: `PRAGMA integrity_check`'s answer.
#[test]
fn child_process_role() {
    let Ok(role) = std::env::var(CHILD_ROLE_ENV) else {
        return;
    };
    let path = PathBuf::from(std::env::var(CHILD_DB_ENV).expect("the child's database"));
    let answer = match role.as_str() {
        "lock" => shared_range_lock_state(&path),
        "write" => {
            let value = std::env::var(CHILD_VALUE_ENV).expect("the value to write");
            let connection = rusqlite::Connection::open(&path).expect("open in the child");
            connection
                .busy_timeout(std::time::Duration::from_secs(10))
                .expect("busy timeout");
            connection
                .execute("INSERT INTO lock_probe (value) VALUES (?1)", [value])
                .expect("insert in the child");
            // Closing is what deletes `-wal`/`-shm` when this connection
            // finds no other process's shared lock; close it explicitly.
            connection.close().map_err(|(_, error)| error).expect("close in the child");
            "DONE".to_string()
        }
        "values" => {
            let connection = rusqlite::Connection::open(&path).expect("open in the child");
            connection
                .busy_timeout(std::time::Duration::from_secs(10))
                .expect("busy timeout");
            let values = {
                let mut statement = connection
                    .prepare("SELECT value FROM lock_probe ORDER BY id")
                    .expect("prepare in the child");
                statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .expect("query in the child")
                    .collect::<Result<Vec<_>, _>>()
                    .expect("read in the child")
            };
            connection.close().map_err(|(_, error)| error).expect("close in the child");
            values.join(",")
        }
        "integrity" => {
            let connection = rusqlite::Connection::open(&path).expect("open in the child");
            let answer: String = connection
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap_or_else(|error| format!("error: {error}"));
            let _ = connection.close();
            answer
        }
        other => panic!("unknown child role {other:?}"),
    };
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    writeln!(stdout, "{ANSWER}{answer}").expect("write the answer");
}

/// SQLite's shared-lock range (`sqlite3.c`: `PENDING_BYTE` 0x40000000,
/// `SHARED_FIRST` = `PENDING_BYTE + 2`, `SHARED_SIZE` 510).
const SHARED_FIRST: libc::off_t = 0x4000_0000 + 2;
const SHARED_SIZE: libc::off_t = 510;

fn shared_range_lock_state(path: &Path) -> String {
    use std::os::fd::AsRawFd as _;
    // This is the child process: it holds no SQLite lock on the file, so
    // closing this descriptor afterwards drops nothing.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open the database file in the child");
    // SAFETY: `flock` is plain data; zeroed is a valid initial value.
    let mut request: libc::flock = unsafe { std::mem::zeroed() };
    request.l_type = libc::F_WRLCK as _;
    request.l_whence = libc::SEEK_SET as _;
    request.l_start = SHARED_FIRST;
    request.l_len = SHARED_SIZE;
    // SAFETY: a valid descriptor and a valid `flock` the call may write.
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut request) };
    assert_eq!(result, 0, "F_GETLK: {}", std::io::Error::last_os_error());
    let unlocked = i64::from(request.l_type) == i64::from(libc::F_UNLCK);
    if unlocked { "FREE" } else { "HELD" }.to_string()
}

/// Run this binary as the other process in `role` and return its answer.
fn child(path: &Path, role: &str, value: Option<&str>) -> String {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command
        .args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ROLE_ENV, role)
        .env(CHILD_DB_ENV, path);
    if let Some(value) = value {
        command.env(CHILD_VALUE_ENV, value);
    }
    let output = command.reliable_output().expect("run the child process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the child ({role}) failed: {}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        // libtest prints `test child_process_role ... ` before the answer, on
        // the same line.
        .find_map(|line| line.split_once(ANSWER).map(|(_, answer)| answer.trim_end()))
        .unwrap_or_else(|| panic!("the child ({role}) gave no answer:\n{stdout}"))
        .to_string()
}

async fn values_through(db: &Database) -> String {
    let values: Vec<String> = sqlx::query_scalar("SELECT value FROM lock_probe ORDER BY id")
        .fetch_all(db.pool())
        .await
        .expect("read through the first opener's pool");
    values.join(",")
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// What a second in-process opener of the same file is.
enum SecondOpener {
    Database,
    ReadOnly,
    /// The chat-history migration's backup of the live file
    /// (`history::migration::backup_before_migration`), which the daemon makes
    /// while its own pool has the file open.
    Backup,
}

async fn a_second_open_keeps_the_first_opener_locked(second: SecondOpener) {
    let directory = tempfile::tempdir().expect("create the test directory");
    let path = directory.path().join("daemon.sqlite");

    // The daemon's first opener: a migrated WAL file, a connection open and
    // past its first read, so it holds its shared lock.
    let first = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open the database");
    sqlx::query("CREATE TABLE lock_probe (id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
        .execute(first.pool())
        .await
        .expect("create the probe table");
    sqlx::query("INSERT INTO lock_probe (value) VALUES ('daemon-1')")
        .execute(first.pool())
        .await
        .expect("write through the first opener");
    assert_eq!(values_through(&first).await, "daemon-1");
    assert_eq!(
        child(&path, "lock", None),
        "HELD",
        "the first opener's open connection holds SQLite's shared lock"
    );

    // Another opener of the same file in the same process.
    let _second = match second {
        SecondOpener::Database => (
            Some(
                Database::open_sqlite_path(&path, &PoolConfig::default())
                    .await
                    .expect("open the database a second time"),
            ),
            None,
        ),
        SecondOpener::ReadOnly => (
            None,
            Some(
                ah_local_db::connection::open_sqlite_read_only(&path)
                    .await
                    .expect("open the database read-only"),
            ),
        ),
        SecondOpener::Backup => {
            let backup = ah_local_db::history::migration::backup_before_migration(&path)
                .expect("back the live database up");
            // The backup holds the row still only in the live file's WAL: its
            // `-wal` was copied and its wal-index is rebuilt on open.
            assert!(
                !sidecar(&backup, "-shm").exists(),
                "the live -shm is not copied"
            );
            assert_eq!(child(&backup, "values", None), "daemon-1");
            assert_eq!(child(&backup, "integrity", None), "ok");
            (None, None)
        }
    };

    assert_eq!(
        child(&path, "lock", None),
        "HELD",
        "a second open in this process took away the shared lock the first opener's \
         connection holds on the database file"
    );

    // Another process writes and closes its last connection, as `ah task
    // create` does. With the shared lock gone it would delete the WAL files
    // under the first opener.
    assert_eq!(child(&path, "write", Some("task-create")), "DONE");
    assert!(
        sidecar(&path, "-wal").exists() && sidecar(&path, "-shm").exists(),
        "another process's close deleted -wal/-shm while this process has the database open"
    );

    // The first opener sees the other process's committed row, and the other
    // process sees the first opener's next one.
    assert_eq!(values_through(&first).await, "daemon-1,task-create");
    sqlx::query("INSERT INTO lock_probe (value) VALUES ('daemon-2')")
        .execute(first.pool())
        .await
        .expect("write through the first opener again");
    assert_eq!(
        child(&path, "values", None),
        "daemon-1,task-create,daemon-2"
    );
    assert_eq!(child(&path, "integrity", None), "ok");
}

#[tokio::test]
async fn a_second_database_open_keeps_the_first_openers_sqlite_lock() {
    a_second_open_keeps_the_first_opener_locked(SecondOpener::Database).await;
}

#[tokio::test]
async fn a_read_only_open_keeps_the_first_openers_sqlite_lock() {
    a_second_open_keeps_the_first_opener_locked(SecondOpener::ReadOnly).await;
}

#[tokio::test]
async fn a_migration_backup_keeps_the_first_openers_sqlite_lock() {
    a_second_open_keeps_the_first_opener_locked(SecondOpener::Backup).await;
}
