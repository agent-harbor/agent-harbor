// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS30: the gated, operator-run conversion of an existing plaintext
//! `daemon.sqlite` (`ah_local_db::daemon_db_conversion::convert_database`;
//! `specs/Encrypted-Chat-History-Database.md` § "Converting an existing
//! database is a gated step (SDS-AREQ14, SDS-AREQ15)").
//!
//! - It refuses without a key escrow outside the database's directory holding
//!   the same key, with a backup path that exists, and while another process
//!   holds the database open; each refusal leaves the database byte-identical
//!   and writes no backup.
//! - It writes a plaintext backup that passes `integrity_check` and holds
//!   every row before it changes the database, then encrypts the database,
//!   which then holds no plaintext and opens under the key; it reports each
//!   phase in order.
//! - The replaced plaintext inode a stale descriptor still names holds no
//!   plaintext.
//!
//! CRITICAL SAFETY: every database, escrow and backup is an invented fixture
//! in a temporary directory, and the key a fixed test constant; no test
//! reaches an OS credential store. No mocks: real SQLCipher, and the "other
//! process" holding the file is this test binary started again
//! (`holder_process_entry`, which does nothing unless its variable is set),
//! so the lock is the real one between two processes.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use ah_local_db::daemon_db_conversion::{
    ConversionError, ConversionPhase, ConversionProgress, ConversionRequest, KeyEscrow,
    convert_database,
};
use ah_local_db::{Database, PoolConfig, sqlite_file_is_plaintext};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const DAEMON_KEY: [u8; 32] = [0x6b; 32];
const SENTINEL: &str = "fixture-sentinel-gated-conversion-91f3";
const HOLD_ENV: &str = "AH_TEST_SDS30_HOLD_DATABASE";
/// Rows in the fixture's second table, so a verification compares more than
/// one table and more than one row.
const EXTRA_ROWS: i64 = 250;

fn key() -> SymmetricKey {
    SymmetricKey::from_bytes(DAEMON_KEY)
}

/// A migrated plaintext `daemon.sqlite` in `dir` with the sentinel and
/// [`EXTRA_ROWS`] more rows, closed (in WAL mode, as every open leaves it).
async fn plaintext_fixture(dir: &Path) -> PathBuf {
    let path = dir.join("daemon.sqlite");
    let db = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open plaintext");
    sqlx::query("CREATE TABLE fixture_notes (id INTEGER PRIMARY KEY, body TEXT)")
        .execute(db.pool())
        .await
        .expect("create the fixture table");
    sqlx::query("INSERT INTO fixture_notes (id, body) VALUES (1, ?)")
        .bind(SENTINEL)
        .execute(db.pool())
        .await
        .expect("insert the sentinel");
    sqlx::query("CREATE TABLE fixture_rows (id INTEGER PRIMARY KEY, body TEXT)")
        .execute(db.pool())
        .await
        .expect("create the second table");
    for id in 0..EXTRA_ROWS {
        sqlx::query("INSERT INTO fixture_rows (id, body) VALUES (?, ?)")
            .bind(id)
            .bind(format!("invented row {id}"))
            .execute(db.pool())
            .await
            .expect("insert a row");
    }
    db.close().await;
    assert!(sqlite_file_is_plaintext(&path).expect("header"));
    path
}

/// An escrow file in `dir` holding `key`.
fn escrow_in(dir: &Path, key: [u8; 32]) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create the escrow directory");
    let escrow = dir.join("daemon-db.key.escrow");
    std::fs::write(&escrow, key).expect("write the escrow");
    escrow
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

/// The bytes of the database and its `-wal`, to prove a refusal changed
/// nothing.
fn snapshot(path: &Path) -> Vec<Vec<u8>> {
    ["", "-wal"]
        .iter()
        .map(|suffix| {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            std::fs::read(&name).unwrap_or_default()
        })
        .collect()
}

/// Record an SDS3 migration of the chat history beside `database`: a
/// `history.sqlite` and its marker, holding `marker` (what the migration
/// writes: `sds3 copy verified`, `sds3 copy unverified: ...`, or an older
/// build's `sds3 copy complete`).
fn record_sds3_migration(database: &Path, marker: &[u8]) {
    let history = ah_local_db::history::history_database_path_beside(database);
    std::fs::write(&history, b"").expect("a history.sqlite");
    let mut name = history.into_os_string();
    name.push(".sds3-migrated");
    std::fs::write(PathBuf::from(name), marker).expect("the migration's marker");
}

/// Run the conversion and collect its progress reports.
async fn convert(
    database: &Path,
    backup: &Path,
    escrow: &Path,
    key: &SymmetricKey,
) -> (
    Result<ah_local_db::daemon_db_conversion::ConversionReport, ConversionError>,
    Vec<ConversionProgress>,
) {
    let reports = Mutex::new(Vec::new());
    let sink = |progress: &ConversionProgress| {
        reports.lock().expect("the report list").push(progress.clone());
    };
    let result = convert_database(&ConversionRequest {
        database,
        backup,
        key_escrow: KeyEscrow::File(escrow),
        key,
        progress: &sink,
        progress_interval: Duration::from_millis(5),
    })
    .await;
    (result, reports.into_inner().expect("the report list"))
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
    writeln!(std::io::stdout(), "HOLDING").expect("write to the parent");
    std::io::stdout().flush().expect("flush");
    let mut sink = String::new();
    let _ = std::io::stdin().read_line(&mut sink);
    db.close().await;
}

/// SDS-AREQ14 and SDS-AREQ15: every gate refuses before anything changes.
/// A missing escrow, an escrow inside the database's directory (named there,
/// or linked there from outside), an escrow with another key, an existing
/// backup path, an already encrypted database and a database another process
/// holds open are each refused; the database is byte-identical afterwards and
/// no backup or keyed copy is left. Control: the same database then converts.
#[tokio::test]
async fn the_gated_conversion_refuses_without_a_valid_escrow_or_a_new_backup_path() {
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).expect("create the data directory");
    let path = plaintext_fixture(&data).await;
    let outside = root.path().join("escrow");
    let good_escrow = escrow_in(&outside, DAEMON_KEY);
    let backup = root.path().join("backups").join("daemon.sqlite.pre-encrypt");
    std::fs::create_dir_all(backup.parent().expect("parent")).expect("create the backup dir");
    let before = snapshot(&path);

    let assert_unchanged = |what: &str| {
        assert_eq!(snapshot(&path), before, "{what}: the database changed");
        assert!(!backup.exists(), "{what}: a backup was left");
        let mut copy = path.as_os_str().to_os_string();
        copy.push(ah_local_db::daemon_db_conversion::ENCRYPTED_COPY_SUFFIX);
        assert!(!Path::new(&copy).exists(), "{what}: a keyed copy was left");
    };

    // No escrow at the path named.
    let (result, _) = convert(&path, &backup, &outside.join("missing"), &key()).await;
    assert!(
        matches!(result, Err(ConversionError::EscrowUnusable { .. })),
        "{result:?}"
    );
    assert_unchanged("missing escrow");

    // An escrow inside the database's directory.
    let inside = escrow_in(&data.join("keys"), DAEMON_KEY);
    let (result, _) = convert(&path, &backup, &inside, &key()).await;
    assert!(
        matches!(
            result,
            Err(ConversionError::EscrowInsideDatabaseDirectory { .. })
        ),
        "{result:?}"
    );
    assert_unchanged("escrow inside the directory");

    // An escrow named outside that links into the directory.
    #[cfg(unix)]
    {
        let link = root.path().join("escrow-link");
        std::os::unix::fs::symlink(&inside, &link).expect("link the escrow");
        let (result, _) = convert(&path, &backup, &link, &key()).await;
        assert!(
            matches!(
                result,
                Err(ConversionError::EscrowInsideDatabaseDirectory { .. })
            ),
            "{result:?}"
        );
        assert_unchanged("escrow linked into the directory");
    }

    // An escrow holding another key.
    let other = escrow_in(&root.path().join("other-escrow"), [0x6c; 32]);
    let (result, _) = convert(&path, &backup, &other, &key()).await;
    assert!(
        matches!(result, Err(ConversionError::EscrowKeyMismatch(_))),
        "{result:?}"
    );
    assert_unchanged("escrow with another key");

    // A backup path that exists is never overwritten.
    let existing = root.path().join("existing-backup");
    std::fs::write(&existing, b"an operator's earlier file").expect("write it");
    let (result, _) = convert(&path, &existing, &good_escrow, &key()).await;
    assert!(
        matches!(result, Err(ConversionError::BackupExists(_))),
        "{result:?}"
    );
    assert_eq!(
        std::fs::read(&existing).expect("read it"),
        b"an operator's earlier file",
        "the existing file is untouched"
    );
    assert_unchanged("existing backup path");

    // A database another process holds open.
    let mut holder = hold_open_in_another_process(&path);
    let (result, reports) = convert(&path, &backup, &good_escrow, &key()).await;
    assert!(
        matches!(result, Err(ConversionError::InUse { .. })),
        "{result:?}"
    );
    assert!(
        !reports.iter().any(|report| matches!(
            report,
            ConversionProgress::Started {
                phase: ConversionPhase::Backup
            }
        )),
        "no backup started under a holder: {reports:?}"
    );
    drop(holder.stdin.take());
    assert!(holder.wait().expect("the holder ends").success());
    assert!(!backup.exists(), "held: a backup was left");
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "held: still plaintext"
    );

    // Control: with every gate met, it converts.
    let (result, _) = convert(&path, &backup, &good_escrow, &key()).await;
    result.expect("the gated conversion runs");
    assert!(!sqlite_file_is_plaintext(&path).expect("header"));

    // An encrypted database is not converted again.
    let second = root.path().join("second-backup");
    let encrypted = snapshot(&path);
    let (result, _) = convert(&path, &second, &good_escrow, &key()).await;
    assert!(
        matches!(result, Err(ConversionError::NotPlaintext(_))),
        "{result:?}"
    );
    assert_eq!(
        snapshot(&path),
        encrypted,
        "the encrypted file is unchanged"
    );
    assert!(!second.exists(), "no second backup");
}

/// SDS-AREQ14: with a matching escrow outside the directory, the conversion
/// writes a plaintext backup that passes `integrity_check` and holds every
/// row, then encrypts the database: no plaintext header or row on disk, and
/// it opens under the key with every row. Each phase is reported, started
/// then finished, in order; the report counts the rows.
#[tokio::test]
async fn the_gated_conversion_writes_a_verified_backup_then_encrypts() {
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).expect("create the data directory");
    let path = plaintext_fixture(&data).await;
    let escrow = escrow_in(&root.path().join("escrow"), DAEMON_KEY);
    let backup = root.path().join("daemon.sqlite.pre-encrypt");

    let (result, reports) = convert(&path, &backup, &escrow, &key()).await;
    let report = result.expect("the gated conversion");
    assert!(report.tables >= 2, "{report:?}");
    assert!(
        report.removed_plaintext_backups.is_empty(),
        "no SDS3 backup was there to remove: {report:?}"
    );
    assert!(
        report.rows >= u64::try_from(EXTRA_ROWS + 1).expect("rows"),
        "{report:?}"
    );

    // The phases, in order, each started then finished.
    let phases: Vec<(ConversionPhase, &str)> = reports
        .iter()
        .filter_map(|report| match report {
            ConversionProgress::Started { phase } => Some((*phase, "started")),
            ConversionProgress::Finished { phase, .. } => Some((*phase, "finished")),
            ConversionProgress::Writing { .. } => None,
        })
        .collect();
    let expected: Vec<(ConversionPhase, &str)> = [
        ConversionPhase::Lock,
        ConversionPhase::Backup,
        ConversionPhase::VerifyBackup,
        ConversionPhase::Export,
        ConversionPhase::VerifyExport,
        ConversionPhase::Replace,
    ]
    .into_iter()
    .flat_map(|phase| [(phase, "started"), (phase, "finished")])
    .collect();
    assert_eq!(phases, expected, "{reports:?}");

    // The backup: plaintext, intact, every row.
    assert!(
        sqlite_file_is_plaintext(&backup).expect("header"),
        "the backup is plaintext"
    );
    let copy =
        rusqlite::Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open the backup");
    let check: String = copy
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("integrity_check");
    assert_eq!(check, "ok");
    let sentinel: String = copy
        .query_row("SELECT body FROM fixture_notes WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the sentinel");
    assert_eq!(sentinel, SENTINEL);
    let rows: i64 = copy
        .query_row("SELECT COUNT(*) FROM fixture_rows", [], |row| row.get(0))
        .expect("count");
    assert_eq!(rows, EXTRA_ROWS);
    drop(copy);

    // The database: encrypted, no plaintext, every row under the key.
    assert!(
        !sqlite_file_is_plaintext(&path).expect("header"),
        "encrypted"
    );
    assert!(
        !on_disk(&path, SENTINEL),
        "no plaintext row in the file or its WAL"
    );
    let db = Database::open_sqlite_path_keyed(&path, &PoolConfig::default(), key())
        .await
        .expect("opens under the key");
    let body: String = sqlx::query("SELECT body FROM fixture_notes WHERE id = 1")
        .fetch_one(db.pool())
        .await
        .expect("read the sentinel")
        .try_get("body")
        .expect("body");
    assert_eq!(body, SENTINEL);
    let count: i64 = sqlx::query("SELECT COUNT(*) AS n FROM fixture_rows")
        .fetch_one(db.read_pool())
        .await
        .expect("count through the read pool")
        .try_get("n")
        .expect("n");
    assert_eq!(count, EXTRA_ROWS);
    db.close().await;
    for leftover in [
        ah_local_db::daemon_db_conversion::ENCRYPTED_COPY_SUFFIX,
        "-shm",
    ] {
        let mut name = path.as_os_str().to_os_string();
        name.push(leftover);
        assert!(!Path::new(&name).exists(), "no {leftover} is left behind");
    }
}

/// Security: the SDS3 migration's `daemon.sqlite.pre-sds3.bak`, with its
/// `-wal` and `-shm`, is a plaintext copy of the database, and it outlived the
/// conversion beside the encrypted file. A conversion that verified the
/// encrypted database removes it; a refused conversion (the control) leaves
/// it, and the conversion's own verified backup is the operator's to keep.
#[tokio::test]
async fn the_gated_conversion_removes_the_plaintext_pre_sds3_backup() {
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).expect("create the data directory");
    let path = plaintext_fixture(&data).await;
    // The SDS3 migration verified its copy of the chat history (#71: an
    // unverified copy stops the conversion, which would remove its backup).
    record_sds3_migration(&path, b"sds3 copy verified\n");
    let pre_sds3 = ah_local_db::history::migration::backup_path_for(&path);
    std::fs::copy(&path, &pre_sds3).expect("the SDS3 migration's backup");
    let mut files = vec![pre_sds3.clone()];
    for suffix in ["-wal", "-shm"] {
        let mut name = pre_sds3.as_os_str().to_os_string();
        name.push(suffix);
        std::fs::write(&name, SENTINEL).expect("a backup sidecar");
        files.push(PathBuf::from(name));
    }
    assert!(on_disk(&pre_sds3, SENTINEL), "the backup is plaintext");
    let backup = root.path().join("daemon.sqlite.pre-encrypt");

    // The control: a refused conversion changes nothing, the backup included.
    let wrong = escrow_in(&root.path().join("other-escrow"), [0x01; 32]);
    let (refused, _) = convert(&path, &backup, &wrong, &key()).await;
    assert!(
        matches!(refused, Err(ConversionError::EscrowKeyMismatch(_))),
        "{refused:?}"
    );
    for file in &files {
        assert!(
            file.exists(),
            "a refused conversion keeps {}",
            file.display()
        );
    }

    let escrow = escrow_in(&root.path().join("escrow"), DAEMON_KEY);
    let (result, _) = convert(&path, &backup, &escrow, &key()).await;
    let report = result.expect("the gated conversion");
    assert!(
        !sqlite_file_is_plaintext(&path).expect("header"),
        "encrypted"
    );
    let left: Vec<&PathBuf> = files.iter().filter(|file| file.exists()).collect();
    assert!(
        left.is_empty(),
        "a plaintext backup of the database survived its conversion: {left:?}"
    );
    assert_eq!(
        report.removed_plaintext_backups, files,
        "the report names what was removed"
    );
    assert!(
        backup.exists(),
        "the conversion's own verified backup is the operator's to keep"
    );
}

/// A conversion whose `--backup` names the SDS3 migration's backup of the
/// database (free once the migration removed it) would write its verified
/// backup there and then remove it with the plaintext copies. It is refused
/// before anything is written, the database byte-identical, in any spelling
/// of the name that reaches the same file.
#[tokio::test]
async fn the_gated_conversion_refuses_a_backup_path_it_would_remove() {
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).expect("create the data directory");
    let path = plaintext_fixture(&data).await;
    let escrow = escrow_in(&root.path().join("escrow"), DAEMON_KEY);
    let before = snapshot(&path);
    let pre_sds3 = ah_local_db::history::migration::backup_path_for(&path);
    let mut wal = pre_sds3.as_os_str().to_os_string();
    wal.push("-wal");
    for backup in [
        pre_sds3.clone(),
        data.join("..").join("data").join("daemon.sqlite.PRE-SDS3.BAK"),
        PathBuf::from(wal),
    ] {
        let (refused, reports) = convert(&path, &backup, &escrow, &key()).await;
        assert!(
            matches!(refused, Err(ConversionError::BackupWouldBeRemoved(_))),
            "{}: {refused:?}",
            backup.display()
        );
        assert!(reports.is_empty(), "nothing started: {reports:?}");
        assert!(!backup.exists(), "nothing written at {}", backup.display());
        assert_eq!(snapshot(&path), before, "the database is unchanged");
    }
}

/// #71: the conversion removes the SDS3 migration's backup of the database,
/// so it refuses while that backup cannot be vouched for: the migration
/// recorded its copy as unverified (the backup holds a record
/// `history.sqlite` lacks), an older build recorded a copy nothing checked,
/// or a backup is there and no verified copy is recorded at all. Each
/// refusal comes before anything is written; the database is byte-identical.
#[tokio::test]
async fn the_gated_conversion_refuses_while_the_sds3_copy_is_unverified() {
    for (case, marker, backup_present) in [
        (
            "unverified",
            Some(&b"sds3 copy unverified: 1 conversation and 0 chat sessions missing\n"[..]),
            false,
        ),
        (
            "an older build's",
            Some(&b"sds3 copy complete\n"[..]),
            false,
        ),
        ("no record, a backup", None, true),
    ] {
        let root = tempfile::tempdir().expect("tempdir");
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).expect("create the data directory");
        let path = plaintext_fixture(&data).await;
        if let Some(marker) = marker {
            record_sds3_migration(&path, marker);
        }
        let pre_sds3 = ah_local_db::history::migration::backup_path_for(&path);
        if backup_present {
            std::fs::copy(&path, &pre_sds3).expect("the SDS3 migration's backup");
        }
        let escrow = escrow_in(&root.path().join("escrow"), DAEMON_KEY);
        let backup = root.path().join("daemon.sqlite.pre-encrypt");
        let before = snapshot(&path);

        let (refused, reports) = convert(&path, &backup, &escrow, &key()).await;
        assert!(
            matches!(&refused, Err(error) if error.to_string().contains("not verified")),
            "{case}: {refused:?}"
        );
        assert!(reports.is_empty(), "{case}: nothing started: {reports:?}");
        assert!(!backup.exists(), "{case}: no backup written");
        assert_eq!(snapshot(&path), before, "{case}: the database is unchanged");
        assert_eq!(
            pre_sds3.exists(),
            backup_present,
            "{case}: the SDS3 backup is left as it was"
        );
    }
}

/// #71: the conversion's own backup is a plaintext copy of the database, so it
/// is refused inside the database's directory (Agent Harbor's state
/// directory, where every sandbox reads what the hide list does not name),
/// before anything is written, and a backup written elsewhere is its owner's
/// alone.
#[tokio::test]
async fn the_gated_conversion_writes_its_backup_owner_only_and_never_beside_the_database() {
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(data.join("backups")).expect("create the data directories");
    let path = plaintext_fixture(&data).await;
    let escrow = escrow_in(&root.path().join("escrow"), DAEMON_KEY);
    let before = snapshot(&path);
    for inside in [
        data.join("daemon.sqlite.pre-encrypt"),
        data.join("backups").join("daemon.sqlite.pre-encrypt"),
        root.path().join("data").join("..").join("data").join("pre-encrypt"),
    ] {
        let (refused, reports) = convert(&path, &inside, &escrow, &key()).await;
        assert!(
            matches!(&refused, Err(error) if error.to_string().contains("sandbox")),
            "{}: {refused:?}",
            inside.display()
        );
        assert!(reports.is_empty(), "nothing started: {reports:?}");
        assert!(!inside.exists(), "nothing written at {}", inside.display());
        assert_eq!(snapshot(&path), before, "the database is unchanged");
    }

    let backup = root.path().join("daemon.sqlite.pre-encrypt");
    let (result, _) = convert(&path, &backup, &escrow, &key()).await;
    result.expect("the gated conversion");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&backup).expect("the backup").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the plaintext backup is its owner's alone");
    }
}

/// A descriptor that still names the replaced plaintext inode reads only a
/// marker that is not a database: no plaintext remains behind it.
#[cfg(unix)]
#[tokio::test]
async fn the_replaced_plaintext_inode_holds_no_plaintext() {
    use std::io::Read as _;
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).expect("create the data directory");
    let path = plaintext_fixture(&data).await;
    let escrow = escrow_in(&root.path().join("escrow"), DAEMON_KEY);
    // A plain descriptor takes no SQLite lock, so the conversion proceeds.
    let mut stale = std::fs::File::open(&path).expect("open the plaintext inode");

    let (result, _) = convert(&path, &root.path().join("backup"), &escrow, &key()).await;
    result.expect("convert");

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

/// Run `git` in `dir` with a fixed identity and no hooks or signing; panics on
/// failure.
fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@test.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

/// SDS-AREQ15 for workstations: a declared escrow (the age file `ah server
/// export-key` writes, and its fingerprint) is accepted only when it lies
/// outside the database's directory, is an age file, names this key, and is
/// committed and published in its repository. Each refusal leaves the
/// database byte-identical; the published escrow then lets the conversion
/// run. The age file here is an invented ciphertext stand-in: the check
/// never decrypts it, which is the point of a declared escrow.
#[tokio::test]
async fn a_declared_escrow_is_accepted_only_when_committed_published_and_of_this_key() {
    use ah_local_db::daemon_db_conversion::{
        ESCROW_FINGERPRINT_SUFFIX, check_declared_escrow, escrow_fingerprint,
    };
    let root = tempfile::tempdir().expect("tempdir");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).expect("create the data directory");
    let path = plaintext_fixture(&data).await;
    let before = snapshot(&path);

    // The infra checkout and its remote.
    let remote = root.path().join("infra.git");
    std::fs::create_dir_all(&remote).expect("create the remote");
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let infra = root.path().join("infra");
    std::fs::create_dir_all(infra.join("secrets")).expect("create the checkout");
    git(&infra, &["init", "-q", "-b", "main"]);
    git(
        &infra,
        &["remote", "add", "origin", remote.to_str().expect("utf-8")],
    );
    let secret = infra.join("secrets").join("daemon-db-workstation.age");
    let fingerprint = {
        let mut name = secret.as_os_str().to_os_string();
        name.push(ESCROW_FINGERPRINT_SUFFIX);
        PathBuf::from(name)
    };
    std::fs::write(
        &secret,
        b"age-encryption.org/v1\n-> X25519 invented-stanza\n--- mac\n",
    )
    .expect("write the secret");
    std::fs::write(&fingerprint, escrow_fingerprint(&key())).expect("write the fingerprint");

    let check = |what: &str| {
        let result = check_declared_escrow(&path, &secret, &key());
        assert_eq!(snapshot(&path), before, "{what}: the database changed");
        result
    };

    // Not yet committed.
    assert!(
        matches!(
            check("untracked"),
            Err(ConversionError::EscrowNotPublished { .. })
        ),
        "an untracked escrow is refused"
    );
    git(&infra, &["add", "secrets"]);
    git(&infra, &["commit", "-q", "-m", "escrow"]);
    assert!(
        matches!(
            check("unpushed"),
            Err(ConversionError::EscrowNotPublished { .. })
        ),
        "a commit on no remote-tracking branch is refused"
    );
    git(&infra, &["push", "-q", "origin", "main"]);
    check("published").expect("a committed, published escrow of this key is accepted");

    // Another key's fingerprint.
    std::fs::write(
        &fingerprint,
        escrow_fingerprint(&SymmetricKey::from_bytes([0x6c; 32])),
    )
    .expect("rewrite the fingerprint");
    assert!(
        matches!(
            check("another key"),
            Err(ConversionError::EscrowFingerprintMismatch(_))
        ),
        "an escrow of another key is refused"
    );
    git(&infra, &["checkout", "-q", "--", "secrets"]);

    // Modified after publishing.
    std::fs::write(
        &secret,
        b"age-encryption.org/v1\n-> X25519 edited\n--- mac\n",
    )
    .expect("edit the secret");
    assert!(
        matches!(
            check("modified"),
            Err(ConversionError::EscrowNotPublished { .. })
        ),
        "a modified escrow is refused"
    );
    git(&infra, &["checkout", "-q", "--", "secrets"]);

    // Not an age file.
    let plain = infra.join("secrets").join("not-age");
    std::fs::write(&plain, DAEMON_KEY).expect("write a plain key");
    assert!(
        matches!(
            check_declared_escrow(&path, &plain, &key()),
            Err(ConversionError::EscrowNotAge(_))
        ),
        "a file that is not an age file is refused"
    );

    // Inside the database's directory.
    let inside = data.join("daemon-db-workstation.age");
    std::fs::copy(&secret, &inside).expect("copy the secret inside");
    assert!(
        matches!(
            check_declared_escrow(&path, &inside, &key()),
            Err(ConversionError::EscrowInsideDatabaseDirectory { .. })
        ),
        "a declared escrow inside the directory is refused"
    );
    std::fs::remove_file(&inside).expect("remove it");

    // The published escrow lets the conversion run.
    let reports = Mutex::new(Vec::new());
    let sink = |progress: &ConversionProgress| {
        reports.lock().expect("the report list").push(progress.clone());
    };
    convert_database(&ConversionRequest {
        database: &path,
        backup: &root.path().join("backup"),
        key_escrow: KeyEscrow::Declared(&secret),
        key: &key(),
        progress: &sink,
        progress_interval: Duration::from_millis(5),
    })
    .await
    .expect("the conversion runs with a published declared escrow");
    assert!(
        !sqlite_file_is_plaintext(&path).expect("header"),
        "encrypted"
    );
}
