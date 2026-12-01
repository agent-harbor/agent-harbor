// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 step 4 in the daemon: with keying switched on by the test hook
//! (`ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV`; it is off in
//! every release build), `ah server start` keys `daemon.sqlite` before
//! anything else in the daemon opens it (`specs/Encrypted-Chat-History-Database.md`
//! § "Encrypting `daemon.sqlite` (SDS3)").
//!
//! - A plaintext database another process holds open stays plaintext, and the
//!   daemon still starts and serves; the next start, with the holder gone,
//!   encrypts it (decision 3b).
//! - The daemon's own openers (the REST server's pool, the notification
//!   store, the reconcilers) then run on the keyed file: the daemon starts,
//!   publishes its REST port (an opener refused at start would stop it).
//! - The encrypted file holds no plaintext, and reads back under the daemon
//!   key the test helper's keyed `ATTACH` uses.
//! - The commands that read a daemon's database they do not own open it
//!   keyed and read-only: `ah server backup-database`, and FSA8's `ah server
//!   import-census` (`specs/Fleet-Session-Archive.md` §3 "The server's
//!   census of imports"), whose fixture rows are invented.
//!
//! # Keys and mocks
//!
//! The daemon key lives in the namespace's injected keys directory
//! (`AH_TEST_INJECTED_KEYS_DIR`, set by [`PrivateDaemon::configure`]); no
//! process reaches the OS keychain. No mocks: the real `ah` binary, its real
//! start sequence and real SQLCipher. The "other process" holding the file is
//! this test process's own SQLite connection.

#![cfg(unix)]

#[path = "common/history_db.rs"]
mod history_db;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use ah_process_output::ReliableOutput as _;
use private_daemon::PrivateDaemon;

const SENTINEL: &str = "fixture-sentinel-daemon-start-61b0";
/// A cold daemon start runs the database migrations; on a loaded shared host
/// that takes tens of seconds.
const READY_WITHIN: Duration = Duration::from_secs(150);
/// How long a daemon may take to shut down after SIGTERM.
const STOP_WITHIN: Duration = Duration::from_secs(60);
/// Stable fragments of the daemon's keying log lines
/// (`daemon::runtime::key_daemon_database`).
const LEFT_PLAINTEXT: &str = "stays plaintext";
/// How long a serving daemon may take to have its keying outcome in its log.
const OUTCOME_LOGGED_WITHIN: Duration = Duration::from_secs(10);
const ENCRYPTED: &str = "encrypted under the daemon key";
/// What the open path says when an unkeyed opener meets the keyed file.
const REFUSAL: &str = "is encrypted and this process has no key for it";

/// A short namespace root under `/tmp`: the control socket must fit `SUN_LEN`.
fn namespace_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-dbk-")
        .tempdir_in("/tmp")
        .expect("create the namespace directory")
}

fn database(daemon: &PrivateDaemon) -> std::path::PathBuf {
    daemon.home().join("daemon.sqlite")
}

/// A plaintext, WAL-mode `daemon.sqlite` with a sentinel row, written as a
/// previous build's daemon left it (migrated by `ah_local_db`).
fn plaintext_database(path: &Path) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(path, &Default::default())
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
        db.close().await;
    });
    assert!(ah_local_db::sqlite_file_is_plaintext(path).expect("header"));
}

/// The arguments of the per-user daemon's start.
const DAEMON_START: &[&str] = &["server", "start", "--no-access-point-loop"];

/// `ah` in `daemon`'s namespace, with keying switched on.
fn ah_in(daemon: &PrivateDaemon) -> Command {
    let home = daemon.home();
    let mut command = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut command);
    for dir in [
        "h",
        "xdg-config",
        "xdg-state",
        "xdg-data",
        "xdg-cache",
        "run",
    ] {
        std::fs::create_dir_all(home.join(dir)).expect("create a home directory");
    }
    command
        .env(ah_local_db::daemon_db_key::TEST_DAEMON_DB_KEYING_ENV, "1")
        // The assertions read the keying outcome's `warn!`/`info!` lines from
        // the daemon's log, so its filter is set here: an inherited
        // `RUST_LOG` (say `error`) would drop them and the log would be empty.
        .env("RUST_LOG", "info")
        .env("HOME", home.join("h"))
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_STATE_HOME", home.join("xdg-state"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env_remove("TMUX");
    command
}

/// `ah server start` in `daemon`'s namespace, with keying switched on, as
/// `start` (and its arguments) say.
fn start_server(daemon: &PrivateDaemon, stderr: &Path, start: &[&str]) -> Child {
    let home = daemon.home();
    let mut command = ah_in(daemon);
    command
        .args(start)
        .arg("--acp-uds")
        .arg(home.join("acp.sock"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(stderr).expect("create the stderr log"))
        .process_group(0)
        .spawn()
        .expect("spawn ah server start")
}

fn log_of(daemon: &PrivateDaemon, stderr: &Path) -> String {
    // The namespace's files, so a failure shows where a log went if it is
    // not at `daemon.log_file()`.
    let files: Vec<String> = walk(daemon.home())
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "log"))
        .map(|path| {
            format!(
                "{} ({} bytes)",
                path.display(),
                path.metadata().map_or(0, |m| m.len())
            )
        })
        .collect();
    format!(
        "log files: {files:?}\n{}\n{}",
        std::fs::read_to_string(daemon.log_file()).unwrap_or_default(),
        std::fs::read_to_string(stderr).unwrap_or_default()
    )
}

/// Every file under `dir`, recursively; unreadable entries are skipped.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// Wait until the daemon publishes its REST port, then stop it. Returns the
/// daemon's log and stderr.
fn run_until_ready_then_stop(daemon: &PrivateDaemon, stderr: &Path) -> String {
    run_until_ready_then_stop_as(daemon, stderr, DAEMON_START)
}

/// [`run_until_ready_then_stop`] for a server started with `start`.
fn run_until_ready_then_stop_as(daemon: &PrivateDaemon, stderr: &Path, start: &[&str]) -> String {
    // Every start appends to the namespace's one log file; start each from an
    // empty one, so a start's assertions see only its own lines.
    let _ = std::fs::remove_file(daemon.log_file());
    let mut server = start_server(daemon, stderr, start);
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        if let Ok(Some(record)) = read_pid_file_opt(&daemon.pid_file()) {
            if record.rest.is_some() {
                break;
            }
        }
        if let Ok(Some(status)) = server.try_wait() {
            panic!(
                "the daemon exited ({status}) before it served\n{}",
                log_of(daemon, stderr)
            );
        }
        assert!(
            Instant::now() < deadline,
            "the daemon did not serve within {READY_WITHIN:?}\n{}",
            log_of(daemon, stderr)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // The keying outcome is logged at start, before the daemon serves, but
    // the log is written by a buffered writer that a daemon stopping on an
    // error may not flush. Read it while the daemon still runs: wait until
    // one of the two outcome lines is in the log file (or give up after
    // OUTCOME_LOGGED_WITHIN and let the caller's assertions report the log).
    let deadline = Instant::now() + OUTCOME_LOGGED_WITHIN;
    while Instant::now() < deadline {
        let log = std::fs::read_to_string(daemon.log_file()).unwrap_or_default();
        if log.contains(LEFT_PLAINTEXT) || log.contains(ENCRYPTED) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // Stop it gracefully, so its log is flushed before it is read: SIGTERM,
    // then wait for the process to exit. Only a daemon that does not stop in
    // time is killed (`PrivateDaemon::stop`).
    let _ = Command::new("kill").args(["-TERM", &server.id().to_string()]).status();
    let deadline = Instant::now() + STOP_WITHIN;
    while Instant::now() < deadline && matches!(server.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(100));
    }
    daemon.stop();
    let _ = server.kill();
    let _ = server.wait();
    // The pid file outlives the daemon; the next start writes a new one.
    let _ = std::fs::remove_file(daemon.pid_file());
    log_of(daemon, stderr)
}

fn on_disk(path: &Path, needle: &str) -> bool {
    ["", "-wal"].iter().any(|suffix| {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        std::fs::read(&name)
            .map(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
            .unwrap_or(false)
    })
}

/// Decision 3b at a real daemon start: a held plaintext file is left as it
/// is and served; the next start, with the holder gone, encrypts it, and the
/// daemon's openers all run on the keyed file.
#[test]
fn the_daemon_keys_its_database_only_at_a_start_that_finds_it_unused() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let path = database(&daemon);
    plaintext_database(&path);

    // Another process holds the file: a WAL connection that has read it.
    let holder = rusqlite::Connection::open(&path).expect("hold the file");
    let held: String = holder
        .query_row("SELECT body FROM fixture_notes WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("the holder reads");
    assert_eq!(held, SENTINEL);

    let first = run_until_ready_then_stop(&daemon, &root.path().join("first.stderr"));
    assert!(
        ah_local_db::sqlite_file_is_plaintext(&path).expect("header"),
        "a held file is not converted\n{first}"
    );
    // Decision 3b: the daemon logs why it left the file plaintext. It
    // published its REST port, so every opener of its start (the REST
    // server's pools among them) opened the file.
    assert!(
        first.contains(LEFT_PLAINTEXT),
        "the daemon says why\n{first}"
    );
    assert!(!first.contains(REFUSAL), "no opener was refused\n{first}");
    drop(holder);

    let second = run_until_ready_then_stop(&daemon, &root.path().join("second.stderr"));
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).expect("header"),
        "the next start encrypts it\n{second}"
    );
    // And it served the keyed file: an opener refused at start stops the
    // daemon before it publishes its REST port.
    assert!(
        second.contains(ENCRYPTED),
        "the daemon reports the conversion\n{second}"
    );
    assert!(!second.contains(LEFT_PLAINTEXT), "{second}");
    assert!(
        !second.contains(REFUSAL),
        "every opener in the daemon is keyed\n{second}"
    );
    assert!(
        !on_disk(&path, SENTINEL),
        "no plaintext row is left on disk"
    );

    // The file reads back under the daemon key, through the test helper's
    // keyed open, and not without it.
    let hex = history_db::daemon_key_hex_from(&path, Some(&daemon.injected_keys_dir()))
        .expect("the daemon key is in the namespace's injected keys");
    let keyed = rusqlite::Connection::open(&path).expect("open");
    let _: String = keyed
        .query_row(&format!("PRAGMA key = \"x'{hex}'\""), [], |row| row.get(0))
        .expect("key the connection");
    let body: String = keyed
        .query_row("SELECT body FROM fixture_notes WHERE id = 1", [], |row| {
            row.get(0)
        })
        .expect("read under the daemon key");
    assert_eq!(body, SENTINEL);
    let unkeyed = rusqlite::Connection::open(&path).expect("open");
    assert!(
        unkeyed
            .query_row("SELECT count(*) FROM sqlite_master", [], |row| row
                .get::<_, i64>(0))
            .is_err(),
        "an unkeyed reader cannot read it"
    );

    // A later start finds it keyed and serves.
    let third = run_until_ready_then_stop(&daemon, &root.path().join("third.stderr"));
    assert!(!third.contains(REFUSAL), "{third}");
}

/// Reads the fixture row of `path` under `hex` (the daemon key), or the
/// error of an unkeyed read when `hex` is `None`.
fn read_sentinel(path: &Path, hex: Option<&str>) -> rusqlite::Result<String> {
    let connection = rusqlite::Connection::open(path)?;
    if let Some(hex) = hex {
        let _: String =
            connection.query_row(&format!("PRAGMA key = \"x'{hex}'\""), [], |row| row.get(0))?;
    }
    connection.query_row("SELECT body FROM fixture_notes WHERE id = 1", [], |row| {
        row.get(0)
    })
}

/// `ah server backup-database --db-path <path> --output <output>` in
/// `daemon`'s namespace; its stdout and stderr, and whether it succeeded.
fn backup(daemon: &PrivateDaemon, path: &Path, output: &Path) -> (bool, String) {
    let result = ah_in(daemon)
        .args(["server", "backup-database", "--db-path"])
        .arg(path)
        .arg("--output")
        .arg(output)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ah server backup-database");
    (
        result.status.success(),
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        ),
    )
}

/// Item 11 of "Who loads the daemon key": the fleet hub's backup. `ah server
/// backup-database` copies a plaintext file plaintext, and an encrypted one
/// encrypted under the same daemon key — it opens under the key and not
/// without it — loading the key from the host's storage as any opener does.
#[test]
fn the_backup_command_copies_the_database_encrypted_under_the_same_key() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let path = database(&daemon);
    plaintext_database(&path);

    // Before keying: the copy is plaintext, as the source is.
    let plain_copy = root.path().join("before.sqlite");
    let (ok, report) = backup(&daemon, &path, &plain_copy);
    assert!(ok, "{report}");
    assert!(ah_local_db::sqlite_file_is_plaintext(&plain_copy).expect("header"));
    assert_eq!(read_sentinel(&plain_copy, None).expect("read"), SENTINEL);

    // A daemon start encrypts the file.
    let started = run_until_ready_then_stop(&daemon, &root.path().join("start.stderr"));
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).expect("header"),
        "{started}"
    );

    let copy = root.path().join("after.sqlite");
    let (ok, report) = backup(&daemon, &path, &copy);
    assert!(ok, "the backup of the encrypted file succeeds\n{report}");
    assert!(
        report.contains("encrypted under the daemon key"),
        "{report}"
    );
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&copy).expect("header"),
        "the copy is encrypted"
    );
    assert!(!on_disk(&copy, SENTINEL), "no plaintext row in the copy");
    let hex = history_db::daemon_key_hex_from(&path, Some(&daemon.injected_keys_dir()))
        .expect("the daemon key is in the namespace's injected keys");
    assert_eq!(
        read_sentinel(&copy, Some(&hex)).expect("the copy opens under the daemon key"),
        SENTINEL
    );
    assert!(read_sentinel(&copy, None).is_err(), "and not without it");

    // A backup never overwrites.
    let (ok, report) = backup(&daemon, &path, &copy);
    assert!(!ok, "{report}");
}

/// Item 11 of "Who loads the daemon key": the fleet hub starts with
/// `--fleet-listen` and `--db-path`, and its access point opens that file for
/// the fleet service. That open now waits for the daemon's start-time keying,
/// so a plaintext file is converted at the hub's start; before, the access
/// point's own pool held it and the conversion left it plaintext.
#[test]
fn the_hub_start_keys_a_plaintext_database_named_by_db_path() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let path = database(&daemon);
    plaintext_database(&path);
    let db_path = path.to_string_lossy().to_string();
    let log = run_until_ready_then_stop_as(
        &daemon,
        &root.path().join("hub.stderr"),
        &[
            "server",
            "start",
            "--no-access-point-loop",
            "--fleet-listen",
            "127.0.0.1:0",
            "--db-path",
            &db_path,
        ],
    );
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).expect("header"),
        "the hub's start encrypts the file its access point opens\n{log}"
    );
    assert!(log.contains(ENCRYPTED), "{log}");
    assert!(!log.contains(LEFT_PLAINTEXT), "{log}");
    assert!(!log.contains(REFUSAL), "every opener is keyed\n{log}");
}

/// One fixture `imported_sessions` row: `(org_id, origin_node, origin_host,
/// agent, native_session_id, native_len)`.
type CensusFixtureRow = (
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static str,
    &'static str,
    i64,
);

/// Invented `imported_sessions` rows for the census. No real session, host
/// or transcript is named.
const CENSUS_FIXTURE: &[CensusFixtureRow] = &[
    ("org-a", "node-1", Some("host-one"), "claude", "s1", 100),
    ("org-a", "node-1", Some("host-one"), "claude", "s2", 50),
    ("org-a", "node-1", Some("host-one"), "codex", "s3", 7),
    ("org-a", "node-2", None, "claude", "s4", 0),
    ("org-b", "node-1", Some("host-one"), "claude", "s5", 3),
];

/// Writes [`CENSUS_FIXTURE`] into the migrated database at `path`. The rows
/// name no `sessions` row: the census reads `imported_sessions` alone, so
/// the fixture connection switches foreign keys off (this SQLite build
/// enables them by default).
fn insert_census_fixture(path: &Path) {
    let connection = rusqlite::Connection::open(path).expect("open the fixture database");
    connection
        .execute_batch("PRAGMA foreign_keys = OFF")
        .expect("switch foreign keys off for the fixture");
    for (index, (org, node, host, agent, native, len)) in CENSUS_FIXTURE.iter().enumerate() {
        connection
            .execute(
                "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
                 native_session_id, origin_host, converter_version, native_len, \
                 native_sha256, imported_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, ?9)",
                rusqlite::params![
                    format!("census-session-{index}"),
                    org,
                    node,
                    agent,
                    native,
                    host,
                    len,
                    "0".repeat(64),
                    "2026-12-01T00:00:00Z",
                ],
            )
            .expect("insert a fixture row");
    }
}

/// `ah server import-census --db-path <path> [--json]` in `daemon`'s
/// namespace: whether it succeeded, its stdout, and stdout with stderr.
fn census(daemon: &PrivateDaemon, path: &Path, json: bool) -> (bool, String, String) {
    let mut command = ah_in(daemon);
    command.args(["server", "import-census", "--db-path"]).arg(path);
    if json {
        command.arg("--json");
    }
    let result = command
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ah server import-census");
    let stdout = String::from_utf8_lossy(&result.stdout).to_string();
    let report = format!("{stdout}\n{}", String::from_utf8_lossy(&result.stderr));
    (result.status.success(), stdout, report)
}

/// The bytes of the database file and its WAL, to show the census changed
/// neither.
fn database_bytes(path: &Path) -> (Vec<u8>, Vec<u8>) {
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    (
        std::fs::read(path).expect("read the database"),
        std::fs::read(&wal).unwrap_or_default(),
    )
}

/// The census [`CENSUS_FIXTURE`] gives, as `ah.server-import-census.v1`.
fn expected_census() -> serde_json::Value {
    serde_json::json!({
        "schema": "ah.server-import-census.v1",
        "rows": [
            {"org_id": "org-a", "origin_node": "node-1", "origin_host": "host-one",
             "agent": "claude", "sessions": 2, "native_bytes": 150},
            {"org_id": "org-a", "origin_node": "node-1", "origin_host": "host-one",
             "agent": "codex", "sessions": 1, "native_bytes": 7},
            {"org_id": "org-a", "origin_node": "node-2", "origin_host": "",
             "agent": "claude", "sessions": 1, "native_bytes": 0},
            {"org_id": "org-b", "origin_node": "node-1", "origin_host": "host-one",
             "agent": "claude", "sessions": 1, "native_bytes": 3},
        ],
        "total": {"sessions": 5, "native_bytes": 160},
    })
}

/// FSA8's server census (`specs/Fleet-Session-Archive.md` §3 "The server's
/// census of imports"): `ah server import-census` counts the imported
/// sessions per origin, from a plaintext database and, after a daemon start
/// encrypted it, from the keyed one, opening it as `backup-database` does
/// (key loaded from the host's storage, read-only) and changing neither.
#[test]
fn the_import_census_counts_imported_sessions_per_origin_without_changing_the_database() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let path = database(&daemon);
    plaintext_database(&path);
    insert_census_fixture(&path);

    let check = |when: &str| {
        let before = database_bytes(&path);
        let (ok, stdout, report) = census(&daemon, &path, true);
        assert!(ok, "{when}: the census succeeds\n{report}");
        let parsed: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("{when}: the census is JSON ({error})\n{report}"));
        assert_eq!(parsed, expected_census(), "{when}");
        assert!(
            before == database_bytes(&path),
            "{when}: the census changed the database"
        );

        let (ok, _, report) = census(&daemon, &path, false);
        assert!(ok, "{when}: the table succeeds\n{report}");
        for needle in ["org-a", "node-2", "host-one", "codex", "150", "160"] {
            assert!(
                report.contains(needle),
                "{when}: the table names {needle}\n{report}"
            );
        }
        assert!(
            before == database_bytes(&path),
            "{when}: the table changed the database"
        );
    };

    check("plaintext");
    let started = run_until_ready_then_stop(&daemon, &root.path().join("start.stderr"));
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).expect("header"),
        "{started}"
    );
    check("encrypted");
}

/// A database without `imported_sessions` (one no import ever reached, or
/// an older schema) gives no rows and a zero total; a missing file fails.
#[test]
fn the_import_census_of_a_database_without_imports_is_empty() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());
    let path = root.path().join("bare.sqlite");
    rusqlite::Connection::open(&path)
        .and_then(|connection| connection.execute_batch("CREATE TABLE unrelated (id INTEGER)"))
        .expect("create a database without imports");

    let (ok, stdout, report) = census(&daemon, &path, true);
    assert!(ok, "{report}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("JSON");
    assert_eq!(
        parsed,
        serde_json::json!({
            "schema": "ah.server-import-census.v1",
            "rows": [],
            "total": {"sessions": 0, "native_bytes": 0},
        }),
        "{report}"
    );

    let (ok, _, report) = census(&daemon, &root.path().join("missing.sqlite"), true);
    assert!(!ok, "a missing database fails\n{report}");
    assert!(
        !root.path().join("missing.sqlite").exists(),
        "and is not created"
    );
}
