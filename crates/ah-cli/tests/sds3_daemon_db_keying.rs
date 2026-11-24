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

/// `ah server start` in `daemon`'s namespace, with keying switched on.
fn start_server(daemon: &PrivateDaemon, stderr: &Path) -> Child {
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
        .env_remove("TMUX")
        .args(["server", "start", "--no-access-point-loop", "--acp-uds"])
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
    // Every start appends to the namespace's one log file; start each from an
    // empty one, so a start's assertions see only its own lines.
    let _ = std::fs::remove_file(daemon.log_file());
    let mut server = start_server(daemon, stderr);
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
