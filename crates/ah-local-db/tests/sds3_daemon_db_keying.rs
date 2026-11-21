// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 cutover step 4: the daemon keys `daemon.sqlite`
//! (`specs/Encrypted-Chat-History-Database.md` § "Encrypting `daemon.sqlite`
//! (SDS3)", decisions 3b and 3c).
//!
//! - The plaintext file is converted only when no other process has it open
//!   ([`Database::open_daemon_database`]): while another process holds it the
//!   daemon opens it as it is, and the next start converts it.
//! - The converted file holds no plaintext, and neither does the replaced
//!   inode a stale descriptor still names.
//! - An opener without the key fails clearly and changes nothing.
//! - A key the daemon installed keys every open of that file in the process,
//!   and a child the daemon starts is handed it through an inherited pipe.
//!
//! CRITICAL SAFETY: every database is an invented fixture in a temporary
//! directory and every key a fixed test constant passed directly; no test
//! reaches the OS credential store. The "other process" is this test binary
//! started again (the `holder_process_entry` and `handoff_child_entry`
//! functions, which do nothing unless their variable is set), so the lock and
//! the descriptor inheritance are the real ones between two processes. No
//! mocks.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[cfg(unix)]
use ah_process_output::ReliableOutput as _;

use ah_local_db::connection::open_sqlite_read_only;
use ah_local_db::daemon_db_key::{
    DAEMON_DB_KEY_FD_ENV, daemon_database_key, forget_daemon_database_key,
    install_daemon_database_key,
};
use ah_local_db::{DaemonDatabaseKeying, Database, Error, PoolConfig, sqlite_file_is_plaintext};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const DAEMON_KEY: [u8; 32] = [0x5a; 32];
const SENTINEL: &str = "fixture-sentinel-keying-4c9e";
const HOLD_ENV: &str = "AH_TEST_SDS3_HOLD_DATABASE";
const CHILD_ENV: &str = "AH_TEST_SDS3_HANDOFF_DATABASE";

fn key() -> SymmetricKey {
    SymmetricKey::from_bytes(DAEMON_KEY)
}

async fn write_sentinel(db: &Database) {
    sqlx::query("CREATE TABLE IF NOT EXISTS fixture_notes (id INTEGER PRIMARY KEY, body TEXT)")
        .execute(db.pool())
        .await
        .expect("create the fixture table");
    sqlx::query("INSERT OR REPLACE INTO fixture_notes (id, body) VALUES (1, ?)")
        .bind(SENTINEL)
        .execute(db.pool())
        .await
        .expect("insert the sentinel");
}

async fn read_sentinel(pool: &sqlx::AnyPool) -> String {
    sqlx::query("SELECT body FROM fixture_notes WHERE id = 1")
        .fetch_one(pool)
        .await
        .expect("read the sentinel")
        .try_get("body")
        .expect("body")
}

/// A migrated plaintext `daemon.sqlite` with the sentinel, closed.
async fn plaintext_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("daemon.sqlite");
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open plaintext");
    write_sentinel(&db).await;
    db.close().await;
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "the fixture is plaintext"
    );
    path
}

/// Whether `needle` occurs in the file or its `-wal`.
fn on_disk(path: &Path, needle: &str) -> bool {
    ["", "-wal"].iter().any(|suffix| {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        std::fs::read(&name)
            .map(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
            .unwrap_or(false)
    })
}

/// This test binary again, running only `entry`.
fn this_binary(entry: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command.args([entry, "--exact", "--nocapture", "--test-threads=1"]);
    command
}

/// Start a process that opens `path` as an ordinary opener does and keeps it
/// open until its standard input closes; returns once it holds the file.
fn hold_open_in_another_process(path: &Path) -> Child {
    let mut child = this_binary("holder_process_entry")
        .env(HOLD_ENV, path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the holder");
    let stdout = child.stdout.take().expect("holder stdout");
    let mut lines = BufReader::new(stdout).lines();
    loop {
        let line = lines
            .next()
            .expect("the holder ended before holding the file")
            .expect("read the holder");
        // libtest prints `test holder_process_entry ... ` before the test's
        // own output, on the same line.
        if line.trim_end().ends_with("HOLDING") {
            break;
        }
    }
    // Keep reading what the holder prints after (libtest's result line), so
    // its standard output never meets a closed pipe.
    std::thread::spawn(move || lines.for_each(drop));
    child
}

/// The holder: does nothing unless [`HOLD_ENV`] is set.
#[tokio::test]
async fn holder_process_entry() {
    let Some(path) = std::env::var_os(HOLD_ENV) else {
        return;
    };
    let db = Database::open_sqlite_path(Path::new(&path), &PoolConfig::default())
        .await
        .expect("the holder opens the file");
    assert_eq!(read_sentinel(db.pool()).await, SENTINEL);
    writeln!(std::io::stdout(), "HOLDING").expect("write to the parent");
    std::io::stdout().flush().expect("flush");
    // Hold until the parent closes our standard input.
    let mut sink = String::new();
    let _ = std::io::stdin().read_line(&mut sink);
    db.close().await;
}

/// Decision 3b: while another process holds the plaintext file, the daemon's
/// open leaves it plaintext and still serves it; the next start, with the
/// holder gone, converts it, and the result holds no plaintext.
#[tokio::test]
async fn conversion_waits_for_a_daemon_start_that_finds_the_file_unused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;

    let mut holder = hold_open_in_another_process(&path);
    let (db, keying) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("the daemon opens a held file");
    assert!(
        matches!(keying, DaemonDatabaseKeying::LeftPlaintext(_)),
        "a held file is not converted: {keying:?}"
    );
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "still plaintext"
    );
    assert_eq!(read_sentinel(db.pool()).await, SENTINEL, "and still served");
    db.close().await;

    drop(holder.stdin.take());
    assert!(holder.wait().expect("the holder ends").success());

    let (db, keying) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("the next start");
    assert_eq!(keying, DaemonDatabaseKeying::Keyed);
    assert_eq!(read_sentinel(db.pool()).await, SENTINEL, "the rows survive");
    assert_eq!(
        read_sentinel(db.read_pool()).await,
        SENTINEL,
        "the read pool is keyed"
    );
    db.close().await;
    assert!(
        !sqlite_file_is_plaintext(&path).expect("header"),
        "no plaintext header"
    );
    assert!(
        !on_disk(&path, SENTINEL),
        "the sentinel is nowhere in the file or its WAL"
    );
    for leftover in [".sds3-enc.tmp", "-shm"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(leftover);
        assert!(!Path::new(&name).exists(), "no {leftover} is left behind");
    }

    let (db, keying) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("a later start");
    assert_eq!(
        keying,
        DaemonDatabaseKeying::Keyed,
        "a keyed file stays keyed"
    );
    db.close().await;
}

/// A descriptor that still names the replaced plaintext inode reads only a
/// marker that is not a database: no plaintext remains behind it, and a
/// SQLite connection on it would fail rather than write where nothing reads.
#[cfg(unix)]
#[tokio::test]
async fn the_replaced_plaintext_inode_holds_no_plaintext() {
    use std::io::Read as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;
    // A plain descriptor takes no SQLite lock, so the conversion proceeds.
    let mut stale = std::fs::File::open(&path).expect("open the plaintext inode");

    let (db, keying) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("convert");
    assert_eq!(keying, DaemonDatabaseKeying::Keyed);
    db.close().await;

    let mut old = Vec::new();
    stale.read_to_end(&mut old).expect("read the replaced inode");
    assert!(!old.is_empty(), "the replaced inode holds the marker");
    assert!(
        !old.starts_with(b"SQLite format 3\0"),
        "it is not a database"
    );
    assert!(
        !old.windows(SENTINEL.len()).any(|w| w == SENTINEL.as_bytes()),
        "no plaintext row is left in the replaced inode"
    );
}

/// An opener without the key meets the keyed file with
/// [`Error::EncryptedWithoutKey`], through the read-write and the read-only
/// open alike, and the file is byte-for-byte unchanged afterwards.
#[tokio::test]
async fn an_opener_without_the_key_fails_clearly_and_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;
    let (db, _) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("convert");
    db.close().await;
    let before = std::fs::read(&path).expect("read the keyed file");

    let error = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect_err("no key, no open");
    assert!(
        matches!(&error, Error::EncryptedWithoutKey { path: refused } if refused == &path),
        "a clear refusal naming the file: {error}"
    );
    assert!(
        error.to_string().contains("only the Agent Harbor daemon opens it"),
        "{error}"
    );
    let error = open_sqlite_read_only(&path).await.expect_err("no key, no read");
    assert!(
        matches!(error, Error::EncryptedWithoutKey { .. }),
        "{error}"
    );

    assert_eq!(
        std::fs::read(&path).expect("read again"),
        before,
        "nothing changed"
    );
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    assert!(!Path::new(&wal).exists(), "no journal was created");
}

/// Decision 3c inside the daemon: once the key is installed for the file,
/// every open of it in the process (read-write and read-only) is keyed, an
/// open of another file is not, and forgetting the key restores the refusal.
#[tokio::test]
async fn an_installed_key_keys_every_open_of_that_file_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;
    let (db, _) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("convert");
    db.close().await;

    // Another spelling of the same file finds the key.
    install_daemon_database_key(&dir.path().join(".").join("daemon.sqlite"), key());
    assert!(daemon_database_key(&path).is_some());
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("an ordinary open in the key holder");
    assert_eq!(read_sentinel(db.pool()).await, SENTINEL);
    write_sentinel(&db).await;
    db.close().await;
    let reader = open_sqlite_read_only(&path).await.expect("a read-only open");
    assert_eq!(read_sentinel(&reader).await, SENTINEL);
    reader.close().await;

    let other = dir.path().join("other.sqlite");
    let db = Database::open_sqlite_path(&other, &PoolConfig::default())
        .await
        .expect("another file opens without a key");
    db.close().await;
    assert!(
        sqlite_file_is_plaintext(&other).expect("header"),
        "and stays plaintext"
    );

    forget_daemon_database_key(&path);
    assert!(matches!(
        Database::open_sqlite_path(&path, &PoolConfig::default()).await,
        Err(Error::EncryptedWithoutKey { .. })
    ));
    assert!(!on_disk(&path, SENTINEL), "keyed writes stay encrypted");
}

/// The child: does nothing unless [`CHILD_ENV`] is set. Installs the key its
/// parent handed it and reads the sentinel through an ordinary open.
#[tokio::test]
async fn handoff_child_entry() {
    let Some(path) = std::env::var_os(CHILD_ENV) else {
        return;
    };
    let installed = ah_local_db::daemon_db_key::install_inherited_daemon_database_key()
        .expect("read the handed key")
        .expect("a key was handed");
    assert!(
        std::env::var_os(DAEMON_DB_KEY_FD_ENV).is_none(),
        "the variable is consumed"
    );
    let db = Database::open_sqlite_path(Path::new(&path), &PoolConfig::default())
        .await
        .expect("the child opens the keyed file");
    let sentinel = read_sentinel(db.pool()).await;
    let mut out = std::io::stdout().lock();
    writeln!(out, "INSTALLED={}", installed.display()).expect("write to the parent");
    writeln!(out, "SENTINEL={sentinel}").expect("write to the parent");
    db.close().await;
}

/// Decision 3c for a child of the daemon: the key travels through an
/// inherited pipe (never an argument or the environment), and the child
/// opens the file with it.
#[cfg(unix)]
#[tokio::test]
async fn a_child_handed_the_key_opens_the_keyed_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;
    let (db, _) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("convert");
    db.close().await;

    let mut without = this_binary("handoff_child_entry");
    without.env(CHILD_ENV, &path).env_remove(DAEMON_DB_KEY_FD_ENV);
    let output = without.reliable_output().expect("run the child without a key");
    assert!(
        !output.status.success(),
        "a child without the key cannot open the file"
    );

    install_daemon_database_key(&path, key());
    let mut child = this_binary("handoff_child_entry");
    child.env(CHILD_ENV, &path);
    let handoff = hand_daemon_database_key_to_child(&mut child, &path)
        .expect("prepare the handoff")
        .expect("this process holds the key");
    let output = child.reliable_output().expect("run the child");
    drop(handoff);
    forget_daemon_database_key(&path);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "the child failed: {stdout}");
    assert!(stdout.contains(&format!("SENTINEL={SENTINEL}")), "{stdout}");
    let hex_key = hex::encode(DAEMON_KEY);
    assert!(!stdout.contains(&hex_key), "the key is not printed");

    let mut unheld = this_binary("handoff_child_entry");
    assert!(
        hand_daemon_database_key_to_child(&mut unheld, &path)
            .expect("no key, nothing to hand")
            .is_none(),
        "a process without the key hands nothing"
    );
}

/// The production gate: keying is off in every release build whatever the
/// environment says, and in a debug build only the test hook turns it on.
#[test]
fn keying_is_off_in_release_builds_and_on_only_by_the_test_hook() {
    use ah_local_db::daemon_db_key::{TEST_DAEMON_DB_KEYING_ENV, keying_enabled_in};
    let on = |name: &str| (name == TEST_DAEMON_DB_KEYING_ENV).then(|| "1".into());
    assert!(!keying_enabled_in(false, on), "a release build never keys");
    assert!(
        keying_enabled_in(true, on),
        "the test hook keys a debug build"
    );
    assert!(!keying_enabled_in(true, |_| None), "off without the hook");
    assert!(
        !keying_enabled_in(true, |name: &str| (name == TEST_DAEMON_DB_KEYING_ENV)
            .then(|| "yes".into())),
        "only `1` turns it on"
    );
}

/// The spawning half of the key handoff, as `ah_core::daemon_db_key_handoff`
/// does it in production. That module needs `libc`, which this crate takes
/// only as a dev-dependency (the platform workspace also resolves
/// `ah-local-db`, and a new normal dependency would change its lock); the
/// payload, the protocol under test, is this crate's
/// (`daemon_database_key_handoff_payload`).
// Unix only: it passes a descriptor across `exec`, as its one caller
// (a `cfg(unix)` test) needs.
#[cfg(unix)]
fn hand_daemon_database_key_to_child(
    command: &mut Command,
    database: &Path,
) -> std::io::Result<Option<std::io::PipeReader>> {
    use std::os::fd::AsRawFd as _;

    let Some(payload) = ah_local_db::daemon_db_key::daemon_database_key_handoff_payload(database)
    else {
        return Ok(None);
    };
    let (reader, mut writer) = std::io::pipe()?;
    writer.write_all(&payload)?;
    drop(writer);
    let fd = reader.as_raw_fd();
    // SAFETY: the closure runs in the forked child before exec and calls only
    // `fcntl`, which is async-signal-safe.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.env(
        ah_local_db::daemon_db_key::DAEMON_DB_KEY_FD_ENV,
        fd.to_string(),
    );
    Ok(Some(reader))
}
