// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 cutover step 4: the daemon keys `daemon.sqlite`
//! (`specs/Encrypted-Chat-History-Database.md` § "Encrypting `daemon.sqlite`
//! (SDS3)", decision 3b, and § "Who loads the daemon key", decision 3c').
//!
//! - The plaintext file is converted only when no other process has it open
//!   ([`Database::open_daemon_database`]): while another process holds it the
//!   daemon opens it as it is, and the next start converts it.
//! - The converted file holds no plaintext, and neither does the replaced
//!   inode a stale descriptor still names.
//! - An opener without the key fails clearly and changes nothing.
//! - A key the daemon installed keys every open of that file in the process,
//!   and a child the daemon starts is handed it through an inherited pipe.
//! - A process the daemon did not start loads the key itself when it opens
//!   the encrypted daemon database (plan step 1), once; a process marked as
//!   sandboxed never calls the loader; a plaintext file opens without a load
//!   and is never converted by a loaded key; a file that is not the daemon
//!   database is never loaded for; a daemon database created while keying is
//!   on is created encrypted.
//!
//! CRITICAL SAFETY: every database is an invented fixture in a temporary
//! directory and every key a fixed test constant, passed directly or written
//! to a test-owned injected key directory (`AH_TEST_INJECTED_KEYS_DIR`,
//! decision 3a); no test reaches the OS credential store. The "other process"
//! is this test binary started again (the `holder_process_entry`,
//! `handoff_child_entry` and `self_load_child_entry` functions, which do
//! nothing unless their variable is set), so the lock, the descriptor
//! inheritance and the environment a process reads are the real ones between
//! two processes.
//!
//! One test double, justified: the self-loading child installs a counting
//! loader factory (`counting_loader`, through the production hook
//! `install_daemon_database_key_loader`). It is a spy, not a stand-in: it
//! returns the production loader (`daemon_database_key_loader`) unchanged and
//! only counts how often the opener asked for it, which is the one fact
//! ("the loader is never called") no other observation proves; a sandboxed
//! process that does not call the loader and one whose loader fails look the
//! same from outside.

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
        matches!(&error, Error::EncryptedWithoutKey { path: refused, .. } if refused == &path),
        "a clear refusal naming the file: {error}"
    );
    assert!(
        error.to_string().contains("the daemon key could not be loaded"),
        "{error}"
    );
    assert!(
        error.to_string().contains("not this process's daemon database"),
        "a fixture elsewhere is never loaded for: {error}"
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

/// The production gate (plan step 6): a release build keys on a platform
/// whose release builds key the file (Linux) and not elsewhere, whatever the
/// environment says; a debug build keys only when the test hook asks.
#[test]
fn keying_follows_the_platform_in_release_builds_and_the_test_hook_in_debug_builds() {
    use ah_local_db::daemon_db_key::{
        RELEASE_BUILD_KEYS_DAEMON_DATABASE, TEST_DAEMON_DB_KEYING_ENV, keying_enabled_in,
    };
    let on = |name: &str| (name == TEST_DAEMON_DB_KEYING_ENV).then(|| "1".into());
    let off = |name: &str| (name == TEST_DAEMON_DB_KEYING_ENV).then(|| "0".into());
    // Release builds follow the platform alone.
    assert!(
        keying_enabled_in(false, true, |_| None),
        "a keying platform's release build keys"
    );
    assert!(
        keying_enabled_in(false, true, off),
        "the test hook cannot turn a release build off"
    );
    assert!(
        !keying_enabled_in(false, false, |_| None),
        "other platforms' release builds do not key"
    );
    assert!(
        !keying_enabled_in(false, false, on),
        "the test hook cannot turn a release build on"
    );
    // Debug builds follow the test hook alone, on every platform.
    for platform_keys in [true, false] {
        assert!(
            keying_enabled_in(true, platform_keys, on),
            "the test hook keys a debug build"
        );
        assert!(
            !keying_enabled_in(true, platform_keys, |_| None),
            "off without the hook"
        );
        assert!(
            !keying_enabled_in(true, platform_keys, |name: &str| (name
                == TEST_DAEMON_DB_KEYING_ENV)
                .then(|| "yes".into())),
            "only `1` turns it on"
        );
    }
    // Linux is the keying platform since step 6; macOS and Windows are not yet.
    assert_eq!(
        RELEASE_BUILD_KEYS_DAEMON_DATABASE,
        cfg!(target_os = "linux")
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

// ---------------------------------------------------------------------------
// Decision 3c': a process the daemon did not start loads the key itself.
// ---------------------------------------------------------------------------

const SELF_LOAD_ENV: &str = "AH_TEST_SDS3_SELF_LOAD_DATABASE";

/// How often the child's openers asked for a daemon-key loader.
static LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The spy factory (see the module header): the production loader, counted.
fn counting_loader(database: &Path) -> ah_local_db::ChatHistoryMasterKeyLoader {
    LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    ah_local_db::history::migration::daemon_database_key_loader(
        ah_local_db::ChatHistoryKeyStorage::OsStore,
        database,
    )
}

/// The self-loading child: does nothing unless [`SELF_LOAD_ENV`] is set.
/// Opens the file twice (read-write, then read-only) as an ordinary opener
/// does, and reports what happened and how often the loader was asked for.
#[tokio::test]
async fn self_load_child_entry() {
    let Some(path) = std::env::var_os(SELF_LOAD_ENV) else {
        return;
    };
    let path = PathBuf::from(path);
    ah_local_db::daemon_db_key::install_daemon_database_key_loader(counting_loader);
    let mut report = Vec::new();
    match Database::open_sqlite_path(&path, &PoolConfig::default()).await {
        Ok(db) => {
            write_sentinel(&db).await;
            report.push(format!("SENTINEL={}", read_sentinel(db.pool()).await));
            db.close().await;
            let reader = open_sqlite_read_only(&path).await.expect("the read-only open");
            report.push(format!("READ_ONLY={}", read_sentinel(&reader).await));
            reader.close().await;
            report.push("RESULT=opened".to_string());
        }
        Err(Error::EncryptedWithoutKey { reason, .. }) => {
            report.push("RESULT=encrypted-without-key".to_string());
            report.push(format!("REASON={reason}"));
        }
        Err(other) => report.push(format!("RESULT=error {other}")),
    }
    report.push(format!(
        "LOADS={}",
        LOADS.load(std::sync::atomic::Ordering::SeqCst)
    ));
    let mut out = std::io::stdout().lock();
    for line in report {
        writeln!(out, "{line}").expect("write to the parent");
    }
}

/// An injected key directory holding the daemon key [`DAEMON_KEY`], as a
/// test harness provides it (decision 3a).
#[cfg(unix)]
fn injected_keys_with_daemon_key(dir: &Path) -> PathBuf {
    let keys = dir.join("injected-keys");
    std::fs::create_dir_all(&keys).expect("create the injected key directory");
    let file = keys.join(ah_local_db::chat_history_keys::injected_key_file_name(
        ah_local_db::history::migration::DAEMON_DB_KEYCHAIN_SERVICE,
        ah_local_db::history::migration::DAEMON_DB_KEYCHAIN_ACCOUNT,
    ));
    ah_local_db::secret_file::create_secret_file(&file, &DAEMON_KEY)
        .expect("write the injected daemon key");
    keys
}

/// An encrypted daemon database under [`DAEMON_KEY`], with the sentinel.
#[cfg(unix)]
async fn encrypted_fixture(dir: &Path) -> PathBuf {
    let path = plaintext_fixture(dir).await;
    let (db, keying) = Database::open_daemon_database(&path, &PoolConfig::default(), key())
        .await
        .expect("convert");
    assert_eq!(keying, DaemonDatabaseKeying::Keyed);
    db.close().await;
    path
}

/// What the self-loading child reported.
#[cfg(unix)]
struct ChildReport {
    lines: Vec<String>,
    raw: String,
}

#[cfg(unix)]
impl ChildReport {
    fn value(&self, name: &str) -> Option<&str> {
        let prefix = format!("{name}=");
        self.lines.iter().find_map(|line| {
            // libtest prints `test self_load_child_entry ... ` before the
            // test's own first line.
            line.split_once(prefix.as_str()).map(|(_, value)| value)
        })
    }
}

/// Run the self-loading child on `database`, as a process the daemon did not
/// start: no handed key, the test hook switching keying on, keys injected
/// from `keys` (or none), `daemon_database` as its own daemon database
/// (`AH_DAEMON_DB_PATH`), and `sandbox_marker` when given.
#[cfg(unix)]
fn run_self_load_child(
    database: &Path,
    daemon_database: &Path,
    keys: Option<&Path>,
    sandbox_marker: Option<(&str, &str)>,
) -> ChildReport {
    let mut child = this_binary("self_load_child_entry");
    child
        .env(SELF_LOAD_ENV, database)
        .env("AH_DAEMON_DB_PATH", daemon_database)
        .env(ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV, "1")
        .env_remove(DAEMON_DB_KEY_FD_ENV)
        .env_remove(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV)
        .env_remove("container")
        .env_remove(ah_local_db::TEST_ISOLATED_OS_STORE_ENV);
    match keys {
        Some(keys) => child.env(ah_local_db::TEST_INJECTED_KEYS_DIR_ENV, keys),
        None => child.env_remove(ah_local_db::TEST_INJECTED_KEYS_DIR_ENV),
    };
    if let Some((name, value)) = sandbox_marker {
        child.env(name, value);
    }
    let output = child.reliable_output().expect("run the self-loading child");
    let raw = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "the child failed: {raw}");
    assert!(
        !raw.contains(&hex::encode(DAEMON_KEY)),
        "the key is not printed"
    );
    ChildReport {
        lines: raw.lines().map(str::to_string).collect(),
        raw,
    }
}

/// Plan step 1: a process the daemon did not start, handed nothing, opens
/// the encrypted daemon database by loading the daemon key itself through
/// the daemon's loader (here from the injected key directory), once for
/// both of its opens, and its writes stay encrypted.
#[cfg(unix)]
#[tokio::test]
async fn a_process_the_daemon_did_not_start_loads_the_key_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = encrypted_fixture(dir.path()).await;
    let keys = injected_keys_with_daemon_key(dir.path());

    let report = run_self_load_child(&path, &path, Some(&keys), None);
    assert_eq!(report.value("RESULT"), Some("opened"), "{}", report.raw);
    assert_eq!(report.value("SENTINEL"), Some(SENTINEL), "{}", report.raw);
    assert_eq!(report.value("READ_ONLY"), Some(SENTINEL), "{}", report.raw);
    assert_eq!(
        report.value("LOADS"),
        Some("1"),
        "one load serves every open: {}",
        report.raw
    );
    assert!(
        !sqlite_file_is_plaintext(&path).expect("header"),
        "still encrypted"
    );
    assert!(
        !on_disk(&path, SENTINEL),
        "the child's writes are encrypted"
    );

    // Without a key to load, the same process is refused, naming why.
    let empty = dir.path().join("no-keys");
    std::fs::create_dir_all(&empty).expect("an empty key directory");
    let report = run_self_load_child(&path, &path, Some(&empty), None);
    assert_eq!(
        report.value("RESULT"),
        Some("encrypted-without-key"),
        "{}",
        report.raw
    );
    assert_eq!(report.value("LOADS"), Some("1"), "{}", report.raw);
    assert!(
        std::fs::read_dir(&empty).expect("list").next().is_none(),
        "a refused load creates no key"
    );
}

/// Plan step 1: a process marked as running in an agent's sandbox, by either
/// marker, never calls the loader, even with a key it could load, and gets
/// `EncryptedWithoutKey`; the file is unchanged.
#[cfg(unix)]
#[tokio::test]
async fn a_sandboxed_process_never_calls_the_loader() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = encrypted_fixture(dir.path()).await;
    let keys = injected_keys_with_daemon_key(dir.path());
    let before = std::fs::read(&path).expect("read the keyed file");

    for marker in [
        (ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1"),
        ("container", "agent-harbor-sandbox"),
    ] {
        let report = run_self_load_child(&path, &path, Some(&keys), Some(marker));
        assert_eq!(
            report.value("RESULT"),
            Some("encrypted-without-key"),
            "{marker:?}: {}",
            report.raw
        );
        assert_eq!(
            report.value("LOADS"),
            Some("0"),
            "{marker:?}: the loader is never called: {}",
            report.raw
        );
        assert!(
            report.value("REASON").is_some_and(|reason| reason.contains("sandbox")),
            "{marker:?}: {}",
            report.raw
        );
    }
    assert_eq!(
        std::fs::read(&path).expect("read again"),
        before,
        "nothing changed"
    );
}

/// Plan step 1: a plaintext daemon database (not yet converted) opens
/// without a key and without a load, with keying on, and stays plaintext:
/// only the daemon converts.
#[cfg(unix)]
#[tokio::test]
async fn a_plaintext_daemon_database_opens_without_a_key_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;
    let keys = injected_keys_with_daemon_key(dir.path());

    let report = run_self_load_child(&path, &path, Some(&keys), None);
    assert_eq!(report.value("RESULT"), Some("opened"), "{}", report.raw);
    assert_eq!(report.value("SENTINEL"), Some(SENTINEL), "{}", report.raw);
    assert_eq!(report.value("LOADS"), Some("0"), "no load: {}", report.raw);
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "not converted"
    );
}

/// An encrypted file that is not this process's daemon database is refused
/// without a keystore call, whatever its name: loading for it would reach
/// for the user's real daemon key.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_is_not_the_daemon_database_is_never_loaded_for() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = encrypted_fixture(dir.path()).await;
    let keys = injected_keys_with_daemon_key(dir.path());
    let elsewhere = dir.path().join("elsewhere").join("daemon.sqlite");

    let report = run_self_load_child(&path, &elsewhere, Some(&keys), None);
    assert_eq!(
        report.value("RESULT"),
        Some("encrypted-without-key"),
        "{}",
        report.raw
    );
    assert_eq!(report.value("LOADS"), Some("0"), "{}", report.raw);
}

/// A daemon database a process creates while keying is on is created
/// encrypted under the loaded daemon key, which the daemon then opens it with.
#[cfg(unix)]
#[tokio::test]
async fn a_daemon_database_created_while_keying_is_on_is_encrypted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let keys = injected_keys_with_daemon_key(dir.path());

    let report = run_self_load_child(&path, &path, Some(&keys), None);
    assert_eq!(report.value("RESULT"), Some("opened"), "{}", report.raw);
    assert_eq!(report.value("LOADS"), Some("1"), "{}", report.raw);
    assert!(
        !sqlite_file_is_plaintext(&path).expect("header"),
        "created encrypted"
    );
    assert!(!on_disk(&path, SENTINEL), "no plaintext row");
    let db = Database::open_sqlite_path_keyed(&path, &PoolConfig::default(), key())
        .await
        .expect("the daemon key opens it");
    assert_eq!(read_sentinel(db.pool()).await, SENTINEL);
    db.close().await;
}

/// A key installed for a file that is plaintext (not yet converted) is not
/// used, so it never converts the file: only the daemon's explicit keyed
/// open does.
#[tokio::test]
async fn an_installed_key_never_converts_a_plaintext_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = plaintext_fixture(dir.path()).await;
    install_daemon_database_key(&path, key());
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("an ordinary open");
    assert_eq!(read_sentinel(db.pool()).await, SENTINEL);
    db.close().await;
    let reader = open_sqlite_read_only(&path).await.expect("a read-only open");
    assert_eq!(read_sentinel(&reader).await, SENTINEL);
    reader.close().await;
    forget_daemon_database_key(&path);
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "still plaintext"
    );
}

/// The sandbox marker: either variable marks the process; an empty or `0`
/// value of the dedicated variable does not, nor does another container's.
#[test]
fn the_sandbox_markers_are_recognized() {
    use ah_local_db::daemon_db_key::{AGENT_SANDBOX_ENV, runs_in_agent_sandbox_in};
    let with = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).into())
        }
    };
    assert!(runs_in_agent_sandbox_in(with(&[(AGENT_SANDBOX_ENV, "1")])));
    assert!(runs_in_agent_sandbox_in(with(&[(
        "container",
        "agent-harbor-sandbox"
    )])));
    assert!(!runs_in_agent_sandbox_in(with(&[])));
    assert!(!runs_in_agent_sandbox_in(with(&[(AGENT_SANDBOX_ENV, "")])));
    assert!(!runs_in_agent_sandbox_in(with(&[(AGENT_SANDBOX_ENV, "0")])));
    assert!(!runs_in_agent_sandbox_in(with(&[("container", "podman")])));
}
