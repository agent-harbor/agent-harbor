// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an idle daemon reads from its database, and whether its write-ahead
//! log comes back after a burst (issue
//! `2026-12-28-a-slow-daemon-waits-for-cpu-and-its-own-avoidable-work-is-the-account-limits-streams-and-summary-fold`,
//! section "The database is re-read while idle").
//!
//! Production daemons with no work read their database at 45-133 MB/s, and
//! their `daemon.sqlite-wal` stays at gigabytes on some hosts. These tests run
//! the daemon in this process ([`ServeArgs::run`]), in a namespace of the
//! test's own (home, state folders, sockets, database) with no network, on a
//! database the test fills with thousands of sessions, and with streams open.
//!
//! - An idle minute reads at most [`IDLE_READ_BOUND`] bytes: the process's
//!   own `rchar` (`/proc/self/io`), which counts every `pread` of the
//!   database and its log. Each thread's share is logged by name, so a
//!   failure names the threads (`sqlx-sqlite-worker` connections, the async
//!   workers, the blocking pool) that read.
//! - After a burst of writes, the log is reset: a later small write starts
//!   the log again from its first frame ([`LOG_FRAMES_BOUND`] frames at most),
//!   and the `-wal` file comes back under [`WAL_FILE_BOUND`] bytes. The first
//!   fails while some connection holds a read position in the old log; the
//!   second fails while nothing ever shortens the file. They are asserted
//!   separately, so the failure says which.
//!
//! Both count bytes and frames, not time.

#![cfg(target_os = "linux")]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_cli::daemon::{DaemonPidFile, ServeArgs};
use futures::StreamExt as _;
use tokio::time::Instant;

/// Sessions the filled database holds.
const SESSIONS: usize = 5_000;
/// Streams open while the daemon idles.
const STREAMS: usize = 8;
/// The idle span measured, after [`SETTLE`].
const IDLE: Duration = Duration::from_secs(60);
/// Time for start-up work (migrations, first reads, backfills) to end before
/// the idle span begins.
const SETTLE: Duration = Duration::from_secs(45);
/// What an idle minute may read: a few reads of the whole filled database.
const IDLE_READ_BOUND: u64 = 16 * 1024 * 1024;
/// The log after a reset and one small write: under the automatic
/// checkpoint's 4000 pages.
const LOG_FRAMES_BOUND: i64 = 4_000;
/// The `-wal` file after the burst: under a sixth of what the burst wrote.
const WAL_FILE_BOUND: u64 = 16 * 1024 * 1024;
/// Rows of [`BURST_ROW_BYTES`] the burst writes (about 96 MB).
const BURST_ROWS: usize = 24_000;
const BURST_ROW_BYTES: usize = 4_000;

const READY_TIMEOUT: Duration = Duration::from_secs(180);

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: the tests are `#[serial_test::serial(env)]`.
        unsafe { std::env::set_var(key, value) };
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match self.previous.as_ref() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

/// The namespace: every path the daemon resolves points inside `tmp`.
struct Namespace {
    _guards: Vec<EnvVarGuard>,
    tmp: tempfile::TempDir,
    db: PathBuf,
}

impl Namespace {
    async fn filled() -> Self {
        let tmp = tempfile::Builder::new().prefix("ahdbr-").tempdir_in("/tmp").expect("namespace");
        let root = tmp.path().to_path_buf();
        let mut guards = Vec::new();
        for (key, dir) in [
            ("AH_HOME", "ah-home"),
            ("HOME", "h"),
            ("XDG_CONFIG_HOME", "xdg-config"),
            ("XDG_STATE_HOME", "xdg-state"),
            ("XDG_DATA_HOME", "xdg-data"),
            ("XDG_CACHE_HOME", "xdg-cache"),
        ] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path).expect("namespace directory");
            guards.push(EnvVarGuard::set(key, &path));
        }
        // No collector calls a real provider.
        guards.push(EnvVarGuard::set(
            "AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY",
            "1",
        ));
        let db = root.join("daemon.sqlite");
        guards.push(EnvVarGuard::set("AH_DAEMON_DB_PATH", &db));
        fill(&db).await;
        Self {
            _guards: guards,
            tmp,
            db,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn serve_args(&self) -> ServeArgs {
        ServeArgs {
            idle_timeout: Some(3_600),
            daemon_child: false,
            pid_file: Some(self.path("daemon.pid")),
            control_sock: Some(self.path("d.sock")),
            rest_host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            rest_port: Some(0),
            no_rest: false,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(self.path("tm.sock")),
            no_recording: false,
            recordings_dir: Some(self.path("recordings")),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        }
    }
}

/// Migrate `db` and fill it with [`SESSIONS`] finished sessions.
async fn fill(db: &Path) {
    let url = format!("sqlite:{}", db.display());
    let database = ah_local_db::Database::open(&url, &Default::default())
        .await
        .expect("create and migrate the database");
    let pool = database.pool().clone();
    let started = chrono::Utc::now() - chrono::Duration::days(3);
    for chunk in (0..SESSIONS).collect::<Vec<_>>().chunks(500) {
        let mut tx = pool.begin().await.expect("begin");
        for index in chunk {
            let at = (started + chrono::Duration::seconds(*index as i64 * 40)).to_rfc3339();
            sqlx::query(
                "INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)",
            )
            .bind(format!("dbreads-session-{index:05}"))
            .bind("completed")
            .bind(at)
            .bind(ah_local_db::DEFAULT_TENANT_ID)
            .execute(&mut *tx)
            .await
            .expect("insert a session");
        }
        tx.commit().await.expect("commit");
    }
    database.close().await;
}

async fn start(namespace: &Namespace) -> (tokio::task::JoinHandle<()>, DaemonPidFile) {
    let args = namespace.serve_args();
    let handle = tokio::spawn(async move {
        let _ = args.run().await;
    });
    let pid_file = namespace.path("daemon.pid");
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() {
                    return (handle, parsed);
                }
            }
        }
        assert!(Instant::now() < deadline, "the daemon did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Open [`STREAMS`] long-lived streams the way wrappers and dashboards do:
/// the activity stream and the account-limits stream, half each. A stream the
/// daemon refuses is logged and left out.
async fn open_streams(base: &str, log: &mut Vec<String>) -> Vec<tokio::task::JoinHandle<()>> {
    let http = reqwest::Client::new();
    let mut streams = Vec::new();
    for index in 0..STREAMS {
        let path = if index % 2 == 0 {
            "/api/v1/metrics/tokens"
        } else {
            "/api/v1/account-limits/events"
        };
        match http.get(format!("{base}{path}")).send().await {
            Ok(response) if response.status().is_success() => {
                let mut body = response.bytes_stream();
                streams.push(tokio::spawn(
                    async move { while body.next().await.is_some() {} },
                ));
            }
            Ok(response) => log.push(format!("stream {path}: {}", response.status())),
            Err(error) => log.push(format!("stream {path}: {error}")),
        }
    }
    log.push(format!("open streams: {}", streams.len()));
    streams
}

/// `rchar` of this process, and of each of its threads by name.
fn reads() -> (u64, BTreeMap<String, u64>) {
    fn rchar(io: &str) -> u64 {
        io.lines()
            .find_map(|line| line.strip_prefix("rchar: "))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0)
    }
    let total = rchar(&std::fs::read_to_string("/proc/self/io").unwrap_or_default());
    let mut by_name = BTreeMap::new();
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        for task in tasks.flatten() {
            let dir = task.path();
            let name = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
            // Thread names carry a number (`ah-blocking-25`): group by the rest.
            let name = name.trim().trim_end_matches(|c: char| c.is_ascii_digit() || c == '-');
            let io = std::fs::read_to_string(dir.join("io")).unwrap_or_default();
            *by_name.entry(name.to_string()).or_insert(0) += rchar(&io);
        }
    }
    (total, by_name)
}

/// The idle daemon reads at most [`IDLE_READ_BOUND`] bytes a minute with
/// [`STREAMS`] streams open on a database of [`SESSIONS`] sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn an_idle_daemon_reads_little_of_its_database() {
    let _env = env_snapshot::EnvSnapshot::take();
    let namespace = Namespace::filled().await;
    let (daemon, pid) = start(&namespace).await;
    let rest = pid.rest.expect("rest");
    let base = format!("http://{}:{}", rest.host, rest.port);
    let mut log = Vec::new();
    let streams = open_streams(&base, &mut log).await;
    tokio::time::sleep(SETTLE).await;

    let (before, before_threads) = reads();
    tokio::time::sleep(IDLE).await;
    let (after, after_threads) = reads();
    let read = after.saturating_sub(before);
    let mut threads: Vec<(u64, &String)> = after_threads
        .iter()
        .map(|(name, bytes)| {
            (
                bytes.saturating_sub(*before_threads.get(name).unwrap_or(&0)),
                name,
            )
        })
        .collect();
    threads.sort_unstable_by(|a, b| b.cmp(a));
    log.push(format!("idle minute: {read} bytes read"));
    for (bytes, name) in threads.iter().take(10) {
        log.push(format!("  {name}: {bytes}"));
    }
    let threads_by_name = std::fs::read_dir("/proc/self/task").map(|t| t.count()).unwrap_or(0);
    log.push(format!("threads: {threads_by_name}"));

    for stream in streams {
        stream.abort();
    }
    daemon.abort();
    let _ = daemon.await;
    assert!(
        read <= IDLE_READ_BOUND,
        "an idle minute read {read} bytes (bound {IDLE_READ_BOUND}):\n{}",
        log.join("\n")
    );
}

/// After a burst of writes with streams open, the log is reset and the
/// `-wal` file comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn the_log_comes_back_after_a_burst_while_streams_are_open() {
    use sqlx::Row as _;
    let _env = env_snapshot::EnvSnapshot::take();
    let namespace = Namespace::filled().await;
    let (daemon, pid) = start(&namespace).await;
    let rest = pid.rest.expect("rest");
    let base = format!("http://{}:{}", rest.host, rest.port);
    let mut log = Vec::new();
    let streams = open_streams(&base, &mut log).await;
    tokio::time::sleep(SETTLE).await;

    // The burst, from a connection of the test's own (any writer's frames
    // grow the same log).
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&namespace.db)
        .busy_timeout(Duration::from_secs(60));
    let writer = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("the test's connection");
    sqlx::query("CREATE TABLE IF NOT EXISTS dbreads_burst (body BLOB NOT NULL)")
        .execute(&writer)
        .await
        .expect("burst table");
    let body = vec![7u8; BURST_ROW_BYTES];
    for _ in 0..(BURST_ROWS / 500) {
        let mut tx = writer.begin().await.expect("begin");
        for _ in 0..500 {
            sqlx::query("INSERT INTO dbreads_burst (body) VALUES (?)")
                .bind(&body)
                .execute(&mut *tx)
                .await
                .expect("burst row");
        }
        tx.commit().await.expect("commit");
    }
    let wal = PathBuf::from(format!("{}-wal", namespace.db.display()));
    let peak = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    log.push(format!("wal after the burst: {peak} bytes"));

    // Some rounds of: let the daemon's checkpoints run, checkpoint, write one
    // small row. A write after a complete checkpoint restarts the log unless a
    // reader still uses its old frames.
    let mut frames = i64::MAX;
    for round in 0..6 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let row = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .fetch_one(&writer)
            .await
            .expect("checkpoint");
        let (busy, log_frames, done): (i64, i64, i64) = (row.get(0), row.get(1), row.get(2));
        sqlx::query("INSERT INTO dbreads_burst (body) VALUES (x'00')")
            .execute(&writer)
            .await
            .expect("small write");
        let row = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .fetch_one(&writer)
            .await
            .expect("checkpoint after the write");
        frames = row.get(1);
        log.push(format!(
            "round {round}: before busy={busy} log={log_frames} checkpointed={done}; \
             after one write log={frames}"
        ));
        if frames <= LOG_FRAMES_BOUND {
            break;
        }
    }
    let size = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
    log.push(format!("wal at the end: {size} bytes"));

    writer.close().await;
    for stream in streams {
        stream.abort();
    }
    daemon.abort();
    let _ = daemon.await;
    assert!(
        frames <= LOG_FRAMES_BOUND,
        "the log was not reset: {frames} frames after a write (bound {LOG_FRAMES_BOUND}); a \
         connection holds a read position in the old log:\n{}",
        log.join("\n")
    );
    assert!(
        size <= WAL_FILE_BOUND,
        "the log was reset but the -wal file stays at {size} bytes (bound {WAL_FILE_BOUND}); \
         nothing shortens it:\n{}",
        log.join("\n")
    );
}
