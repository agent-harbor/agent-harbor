// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of `ah_db_status` and the per-pool page-cache totals. Each test runs
//! in its own process (nextest), so the process-wide totals start at zero.

use std::time::Duration;

use ah_vault_crypto::SymmetricKey;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Connection as _, Executor as _, Row as _};

use super::*;
use crate::connection::{Database, PoolConfig, sqlite_url_from_path};
use crate::history::fts_store::{Fts5HistoryStore, history_database_key};

/// How long a test waits for a released connection's read to land.
const SETTLE: Duration = Duration::from_secs(5);

/// Wait until `done` holds, or panic with `what` after [`SETTLE`].
async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + SETTLE;
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The pool name `ah_db_status()` answers on a connection of `$pool`. A
/// connection is named by its first release's read, so the macro releases
/// and asks again until a connection answers, or [`SETTLE`] passes. A
/// connection that answers NULL has not been released yet.
macro_rules! named_pool_of {
    ($pool:expr) => {{
        let pool = $pool;
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let mut connection = pool.acquire().await.expect("acquire");
            let answer: Option<String> = sqlx::query("SELECT ah_db_status()")
                .fetch_one(&mut *connection)
                .await
                .expect("ah_db_status() answers")
                .get(0);
            let idle = pool.num_idle();
            drop(connection);
            if answer.is_some() || tokio::time::Instant::now() >= deadline {
                break answer;
            }
            wait_for("the connection to return to its pool", || {
                pool.num_idle() > idle
            })
            .await;
        }
    }};
}

/// A history store over `path` (encrypted, as in production).
async fn history(path: &std::path::Path) -> (Fts5HistoryStore, SymmetricKey) {
    let key = history_database_key(&SymmetricKey::from_bytes([0x3C; 32]));
    let store = Fts5HistoryStore::open(path, key.clone()).await.expect("open history");
    (store, key)
}

/// Every pool's connections can call `ah_db_status`, and each answers its
/// own pool's name: `main`, `read` and `side` over `daemon.sqlite`,
/// `notification` and `notification_poll` over notification routing's file,
/// `history`, and the `backup` connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_pool_connection_can_call_ah_db_status() {
    let dir = tempfile::tempdir().expect("dir");
    let url = sqlite_url_from_path(&dir.path().join("daemon.sqlite")).expect("url");
    let db = Database::open(&url, &PoolConfig::default()).await.expect("db");
    let side = db.side_read_connection().expect("a file database has a side connection");
    let history_path = dir.path().join("history.sqlite");
    let (history, history_key) = history(&history_path).await;
    ah_notification_routing::store::install_sqlite_pool_observer(observe_named_sqlite_pool);
    let notifications = ah_notification_routing::NotificationStore::open_at_url(
        &dir.path().join("notifications.sqlite").to_string_lossy(),
    )
    .await
    .expect("notification store");
    let polls = notifications
        .sqlite_poll_pool()
        .expect("a SQLite store polls on SQLite")
        .clone();

    let answers = [
        ("main", named_pool_of!(db.pool())),
        ("read", named_pool_of!(db.read_pool())),
        ("side", named_pool_of!(&side)),
        ("notification", named_pool_of!(notifications.pool())),
        ("notification_poll", named_pool_of!(&polls)),
        ("history", named_pool_of!(history.pool())),
    ];
    for (pool, answer) in &answers {
        assert_eq!(
            answer.as_deref(),
            Some(*pool),
            "the {pool} pool's connection was not named {pool}"
        );
    }
    drop(history);
    let mut backup = crate::history::backup::keyed_connection(&history_path, &history_key, true)
        .await
        .expect("backup connection");
    let backup_answer: Option<String> = sqlx::query("SELECT ah_db_status()")
        .fetch_one(&mut backup)
        .await
        .expect("ah_db_status() answers on the backup connection")
        .get(0);
    assert_eq!(
        backup_answer.as_deref(),
        Some("backup"),
        "the backup connection was not named backup"
    );
    // Vacuity guard: seven distinct answers, so no pool passed on another's name.
    let mut names: Vec<&str> = answers.iter().filter_map(|(_, answer)| answer.as_deref()).collect();
    names.push("backup");
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 7, "seven pools, seven names: {names:?}");

    // Negative control: a connection no pool opened has the function (it is
    // registered process-wide) but no pool, so it answers NULL.
    let mut plain = sqlx::SqliteConnection::connect("sqlite::memory:").await.expect("plain");
    let plain_answer: Option<String> = sqlx::query("SELECT ah_db_status()")
        .fetch_one(&mut plain)
        .await
        .expect("callable")
        .get(0);
    assert_eq!(
        plain_answer, None,
        "a connection no pool opened is named by none"
    );
}

/// A file database of `rows` rows, for reads that hit and miss the cache.
async fn file_with_rows(path: &std::path::Path, rows: i64) -> SqliteConnectOptions {
    let options = SqliteConnectOptions::new().filename(path).create_if_missing(true);
    let mut writer = sqlx::SqliteConnection::connect_with(&options).await.expect("writer");
    writer
        .execute("CREATE TABLE cached (n INTEGER PRIMARY KEY, pad TEXT NOT NULL)")
        .await
        .expect("table");
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?) \
         INSERT INTO cached SELECT i, printf('%0500d', i) FROM n",
    )
    .bind(rows)
    .execute(&mut writer)
    .await
    .expect("rows");
    writer.close().await.expect("close writer");
    options
}

/// A connection's own counters: cache hits, misses, bytes used.
async fn own_counters(connection: &mut sqlx::SqliteConnection) -> (u64, u64, i64) {
    let row = sqlx::query("SELECT ah_db_status(7), ah_db_status(8), ah_db_status(1)")
        .fetch_one(connection)
        .await
        .expect("raw counters");
    let (hits, misses, used): (i64, i64, i64) = (row.get(0), row.get(1), row.get(2));
    (
        u64::try_from(hits).expect("hits"),
        u64::try_from(misses).expect("misses"),
        used,
    )
}

/// A pool's totals are the sum of its connections' counters: two
/// connections read the same table, and after both are released the pool's
/// hits, misses and bytes used are their sums.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pools_totals_sum_its_connections() {
    let dir = tempfile::tempdir().expect("dir");
    let options = file_with_rows(&dir.path().join("cached.sqlite"), 2_000).await;
    // Lazy: no connection is opened, used and released before the test's own.
    let pool = observed(
        SqlitePoolOptions::new().min_connections(0).max_connections(2),
        Pool::Read,
    )
    .connect_lazy_with(options);
    let mut first = pool.acquire().await.expect("first");
    // Opened apart, so each connection has its own read gate.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut second = pool.acquire().await.expect("second");
    let mut own = Vec::new();
    for (reads, connection) in [(3, &mut first), (5, &mut second)] {
        for _ in 0..reads {
            sqlx::query("SELECT sum(length(pad)) FROM cached")
                .execute(&mut **connection)
                .await
                .expect("read");
        }
        own.push(own_counters(connection).await);
    }
    // Vacuity guard: both connections hit and missed, and differently, so a
    // total that kept only one connection's counters is not their sum.
    for (hits, misses, used) in &own {
        assert!(
            *hits > 0 && *misses > 0 && *used > 0,
            "each connection used its cache: {own:?}"
        );
    }
    assert_ne!(
        own[0], own[1],
        "the two connections read differently: {own:?}"
    );
    drop(first);
    drop(second);
    let expected = (
        own[0].0 + own[1].0,
        own[0].1 + own[1].1,
        own[0].2 + own[1].2,
    );
    wait_for("both connections' reads", || pool.num_idle() == 2).await;
    let read = totals(Pool::Read);
    assert_eq!(
        (read.hits, read.misses, read.used_bytes),
        expected,
        "the pool's totals are not the sum of its connections' counters"
    );
    assert_eq!(read.status_errors, 0);
    // Negative control: a pool none of these connections belongs to is unchanged.
    assert_eq!(
        totals(Pool::Side),
        PoolTotals::default(),
        "another pool's totals moved"
    );
}

/// Replace the three-argument `ah_db_status` of `connection` with one that
/// always fails. The registered function takes any number of arguments; a
/// function of exactly three is chosen over it for the pool's read.
async fn fail_status_reads(connection: &mut sqlx::SqliteConnection) {
    unsafe extern "C" fn fail(
        context: *mut ffi::sqlite3_context,
        _argc: c_int,
        _argv: *mut *mut ffi::sqlite3_value,
    ) {
        // SAFETY: a live call's context; SQLite copies the message.
        unsafe { result_error(context, "injected status failure") };
    }
    let mut handle = connection.lock_handle().await.expect("handle");
    // SAFETY: the handle is the open connection, locked for this call.
    let rc = unsafe {
        ffi::sqlite3_create_function_v2(
            handle.as_raw_handle().as_ptr(),
            FUNCTION_C.as_ptr().cast(),
            3,
            ffi::SQLITE_UTF8,
            std::ptr::null_mut(),
            Some(fail),
            None,
            None,
            None,
        )
    };
    assert_eq!(rc, ffi::SQLITE_OK, "the failing function was registered");
}

async fn raw_handle(connection: &mut sqlx::SqliteConnection) -> usize {
    connection.lock_handle().await.expect("handle").as_raw_handle().as_ptr() as usize
}

/// A status read that fails leaves the release intact: the connection goes
/// back to its pool and is handed out again, and the pool counts one error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_status_read_keeps_the_release_and_counts_an_error() {
    let dir = tempfile::tempdir().expect("dir");
    let options = file_with_rows(&dir.path().join("cached.sqlite"), 100).await;
    let pool = |name| {
        observed(
            SqlitePoolOptions::new().min_connections(0).max_connections(1),
            name,
        )
        .connect_lazy_with(options.clone())
    };
    let failing = pool(Pool::Notification);
    let healthy = pool(Pool::NotificationPoll);

    let mut connection = failing.acquire().await.expect("acquire");
    fail_status_reads(&mut connection).await;
    let before = raw_handle(&mut connection).await;
    drop(connection);
    wait_for("the failed read to be counted", || {
        totals(Pool::Notification).status_errors == 1
    })
    .await;
    // Not `wait_for`: a connection that never returns is the finding here,
    // not a timeout.
    let deadline = tokio::time::Instant::now() + SETTLE;
    while failing.num_idle() != 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        failing.num_idle(),
        1,
        "a failing status read broke the release"
    );
    let mut again = failing.acquire().await.expect("acquire again");
    assert_eq!(
        (failing.size(), raw_handle(&mut again).await),
        (1, before),
        "a failing status read broke the release"
    );
    // Vacuity guard: the injected function is what the pool's read called.
    let injected = sqlx::query("SELECT ah_db_status('notification', NULL, NULL)")
        .execute(&mut *again)
        .await;
    assert!(injected.is_err(), "the read fails on this connection");

    // Negative control: a healthy pool's release reads and counts no error.
    let mut connection = healthy.acquire().await.expect("healthy acquire");
    sqlx::query("SELECT count(*) FROM cached")
        .execute(&mut *connection)
        .await
        .expect("read");
    drop(connection);
    wait_for("the healthy read", || {
        let poll = totals(Pool::NotificationPoll);
        poll.hits + poll.misses > 0
    })
    .await;
    assert_eq!(
        totals(Pool::NotificationPoll).status_errors,
        0,
        "a healthy read counted an error"
    );
}

/// A slow acquisition from the history pool is labelled `history` in
/// `ah_hub_db_pool_acquire_duration_seconds`, not `main`.
#[tokio::test(flavor = "current_thread")]
async fn a_history_acquire_is_labelled_history() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let subscriber =
        tracing_subscriber::registry().with(ah_logging::hub_perf::pool_acquire_layer());
    let _guard = tracing::subscriber::set_default(subscriber);
    let dir = tempfile::tempdir().expect("dir");
    let (history, _) = history(&dir.path().join("history.sqlite")).await;
    let pool = history.pool().clone();
    let max = pool.options().get_max_connections() as usize;
    let mut held = Vec::new();
    for _ in 0..max {
        held.push(pool.acquire().await.expect("hold"));
    }
    let released = held.pop().expect("one to release");
    let wait = Pool::History.slow_acquire_threshold() + Duration::from_millis(300);
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        drop(released);
    });
    let started = std::time::Instant::now();
    let _slow = pool.acquire().await.expect("the slow acquire");
    let waited = started.elapsed();
    // Vacuity guard: the acquisition was slower than the pool's threshold.
    assert!(
        waited > Pool::History.slow_acquire_threshold(),
        "waited only {waited:?}"
    );
    let rendered = ah_hub_metrics::hub().render();
    let count = |pool: &str| {
        rendered
            .lines()
            .filter(|line| {
                line.starts_with("ah_hub_db_pool_acquire_duration_seconds_count{")
                    && line.contains(&format!("pool=\"{pool}\""))
            })
            .map(|line| line.rsplit(' ').next().and_then(|n| n.parse::<f64>().ok()).unwrap_or(0.0))
            .sum::<f64>()
    };
    assert_eq!(
        count("history"),
        1.0,
        "a slow history acquire was not labelled history:\n{rendered}"
    );
    // Negative control: nothing was recorded as the main pool's.
    assert_eq!(
        count("main"),
        0.0,
        "a history acquire was labelled main:\n{rendered}"
    );
}
