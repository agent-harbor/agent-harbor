// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The running list is answered from the roster of active sessions and costs
//! the same whatever the history holds (Hub Hot-Path Performance HHP-M3;
//! `specs/REST-Service/API.md` § Hot-path performance architecture,
//! HPA-AREQ1: "none of them costs more as the hub's history grows").
//!
//! A single-user hub that lists recordings (the shape of the production hub,
//! where `GET /api/v1/sessions?status=running` read every row of the history
//! before HHP-M3) holds 10 running sessions: 5 whose rows were written before
//! the server started (the roster's startup seed enters them) and 5 written
//! through the store after it started (the lifecycle journal feeds them). The
//! list is read once, then 10,000 ended sessions are added to the history
//! behind the server's back and the list is read again. Both reads return the
//! 10, run the same number of statements, and every statement that touches
//! the `sessions` or `recording_summaries` tables names the sessions it reads
//! by id: none scans them.
//!
//! The statements are counted as the database driver ran them, from sqlx's
//! statement log (target `sqlx::query`), as `tests/usage_post_statements.rs`
//! counts them; counting inside the handler would trust the code under test.
//!
//! # Mocks
//!
//! None: a real server over real HTTP on a real SQLite database. The task
//! controller is the harness' test controller; no session is launched.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_local_db::{Database, PoolConfig};
use ah_rest_api_contract::SessionStatus;
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::Value;
use sqlx::ConnectOptions as _;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

const RUNNING: usize = 10;
const HISTORY: usize = 10_000;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-roster-running-list");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// Every statement sqlx logged (target `sqlx::query`), whitespace collapsed
/// and lowercased, in the order they ran.
#[derive(Clone, Default)]
struct Statements(Arc<Mutex<Vec<String>>>);

impl Statements {
    fn len(&self) -> usize {
        self.0.lock().expect("statements").len()
    }

    fn since(&self, mark: usize) -> Vec<String> {
        self.0.lock().expect("statements")[mark..].to_vec()
    }
}

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if matches!(field.name(), "summary" | "db.statement") {
            self.0.push(' ');
            self.0.push_str(value);
        }
    }

    fn record_debug(&mut self, _field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut text = StatementText(String::new());
        event.record(&mut text);
        let normalized = text.0.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        self.0.lock().expect("statements").push(normalized);
    }
}

/// The statements of the server's periodic background jobs, which the
/// statement log records in the same window as the request (it cannot tell
/// which task ran a statement): rate-limit parking's sweep
/// (`ah_local_db::rate_limit_parking`), the task-operation and workflow-run
/// recoveries, the delivery-operation sweep and the session suggestions' reads.
/// Recognised by their tables, so that the request's own statements are what
/// the assertions see.
fn is_background_job(statement: &str) -> bool {
    [
        "org_id_text, status from sessions",
        "from task_operations",
        "from workflow_runs",
        "session_delivery_operations",
        "suggester_kind",
        "strftime(",
    ]
    .iter()
    .any(|marker| statement.contains(marker))
}

/// Whether `statement` reads or writes a table whose size grows with the
/// history without naming the sessions it touches by id.
fn scans_history(statement: &str) -> bool {
    let touches = [
        "from sessions",
        "join sessions",
        "update sessions",
        "recording_summaries",
    ]
    .iter()
    .any(|table| statement.contains(table));
    let by_id = ["id = ?", "id in (", "id = $", "id = any("]
        .iter()
        .any(|key| statement.contains(key));
    touches && !by_id
}

/// Turn the statement log on for both of `db`'s pools, and wait until it is
/// seen to work.
async fn log_statements(db: &Database, statements: &Statements) {
    for pool in [db.pool(), db.read_pool()] {
        let with_log = (*pool.connect_options())
            .clone()
            .log_statements(log::LevelFilter::Trace)
            .log_slow_statements(
                log::LevelFilter::Trace,
                std::time::Duration::from_secs(3600),
            );
        pool.set_connect_options(with_log);
        let mut opened = Vec::new();
        for _ in 0..pool.size() {
            opened.push(pool.acquire().await.expect("acquire"));
        }
        for connection in opened {
            connection.close().await.expect("close");
        }
    }
    sqlx::query("SELECT 1 AS statement_log_probe")
        .execute(db.pool())
        .await
        .expect("probe");
    sqlx::query("SELECT 1 AS read_pool_log_probe")
        .execute(db.read_pool())
        .await
        .expect("read pool probe");
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    let seen = |needle: &str| statements.since(0).iter().any(|text| text.contains(needle));
    while !(seen("statement_log_probe") && seen("read_pool_log_probe")) {
        assert!(Instant::now() < deadline, "the statement log is on");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Insert `count` sessions with `status`, ids `{prefix}-{n}`, in one
/// transaction, as rows of the default organization.
async fn insert_rows(db: &Database, prefix: &str, count: usize, status: &str, ended: bool) {
    let mut tx = db.pool().begin().await.expect("begin");
    for index in 0..count {
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at, ended_at) \
             VALUES (?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 days'), \
                     CASE WHEN ? THEN strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 days') END)",
        )
        .bind(format!("{prefix}-{index:05}"))
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind(status)
        .bind(ended)
        .execute(&mut *tx)
        .await
        .expect("insert a session row");
    }
    tx.commit().await.expect("commit");
}

/// The ids `GET /api/v1/sessions?status=running` lists, the statements it
/// ran and how long it took.
async fn list_running(
    harness: &RestHarness,
    key: &str,
    statements: &Statements,
) -> (BTreeSet<String>, Vec<String>, std::time::Duration) {
    // A statement of an earlier request may be logged just after it answered
    // (sqlx logs when its worker drops the statement): let the server go
    // quiet first.
    until_quiet(
        statements,
        std::time::Duration::from_millis(500),
        std::time::Duration::from_secs(60),
    )
    .await;
    let mark = statements.len();
    let started = Instant::now();
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions?status=running&perPage=50",
            harness.rest_url
        ))
        .header("authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("list");
    let elapsed = started.elapsed();
    assert_eq!(response.status().as_u16(), 200, "the list answers");
    let body = response.json::<Value>().await.expect("JSON");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let ran = statements
        .since(mark)
        .into_iter()
        .filter(|statement| !is_background_job(statement))
        .collect::<Vec<_>>();
    let ids = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["id"].as_str().expect("id").to_string())
        .collect();
    (ids, ran, elapsed)
}

/// Wait until no statement has been logged for `quiet`, at most `limit`
/// (then go on: a busy background job is excluded by
/// [`is_background_job`]).
async fn until_quiet(
    statements: &Statements,
    quiet: std::time::Duration,
    limit: std::time::Duration,
) {
    let deadline = Instant::now() + limit;
    let mut count = statements.len();
    let mut since = Instant::now();
    while Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let now = statements.len();
        if now != count {
            count = now;
            since = Instant::now();
        } else if since.elapsed() >= quiet {
            return;
        }
    }
}

#[tokio::test]
async fn running_list_is_constant_in_history() {
    let mut log = TestLog::new("running_list_is_constant_in_history");
    let statements = Statements::default();
    let subscriber = tracing_subscriber::registry().with(
        statements.clone().with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::TRACE),
        ),
    );
    // Global: SQLite statements run on sqlx's worker threads. This binary
    // holds this one test, so nothing else installs a subscriber.
    tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");

    let dir = tempfile::tempdir().expect("temp dir");
    let recordings = dir.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("recordings dir");
    let db = Arc::new(
        Database::open_sqlite_path(
            &dir.path().join("hub.sqlite"),
            &PoolConfig {
                min_connections: 0,
                max_connections: 4,
                ..PoolConfig::default()
            },
        )
        .await
        .expect("open the hub database"),
    );
    log_statements(&db, &statements).await;

    // Five running sessions before the start: the seed enters them.
    insert_rows(&db, "seeded", RUNNING / 2, "running", false).await;

    let key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(key.clone()),
        jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::SingleUser,
        recordings_dir: Some(recordings),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        config,
        Arc::clone(&db),
    )
    .await;

    // Five more through the store after the start: the journal feeds them.
    let mut expected = (0..RUNNING / 2).map(|n| format!("seeded-{n:05}")).collect::<BTreeSet<_>>();
    for _ in 0..RUNNING / 2 {
        let id = harness
            .session_store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let mut session = harness
            .session_store
            .get_session(&id)
            .await
            .expect("read")
            .expect("the session");
        session.session.status = SessionStatus::Running;
        harness.session_store.update_session(&id, &session).await.expect("run it");
        expected.insert(id);
    }
    let topics = harness.session_store.active_sessions().expect("the store keeps topics");
    assert!(
        topics.roster.is_seeded(),
        "the harness seeds the roster before serving"
    );

    let (listed, without_history, elapsed) = list_running(&harness, &key, &statements).await;
    log.line(format!(
        "H=0: {} statements in {elapsed:?}",
        without_history.len()
    ));
    for statement in &without_history {
        log.line(format!("  {statement}"));
    }
    assert_eq!(listed, expected, "the running sessions, with no history");

    // The history grows behind the server's back: ended sessions, as a hub
    // accumulates them (no store write, so the roster never hears of them,
    // as it never needs to).
    let inserting = Instant::now();
    insert_rows(&db, "history", HISTORY, "completed", true).await;
    log.line(format!(
        "inserted {HISTORY} ended sessions in {:?}",
        inserting.elapsed()
    ));

    let (listed, with_history, elapsed) = list_running(&harness, &key, &statements).await;
    log.line(format!(
        "H={HISTORY}: {} statements in {elapsed:?}",
        with_history.len()
    ));
    for statement in &with_history {
        log.line(format!("  {statement}"));
    }
    assert_eq!(
        listed, expected,
        "the running sessions, with {HISTORY} ended ones"
    );
    let scans = with_history.iter().filter(|s| scans_history(s)).cloned().collect::<Vec<_>>();
    assert!(
        scans.is_empty(),
        "no statement scans the history: {scans:#?}"
    );
    // The statements over the tables that grow with the history are the
    // same with 10,000 ended sessions as with none. The whole count is not
    // compared: background jobs (task operations, delivery sweeps) log their
    // statements into the same window, and the page's cost reads (L1,
    // HHP-M2) vary with the sessions' cache state.
    let history_tables = |statements: &[String]| {
        statements
            .iter()
            .filter(|s| {
                ["from sessions", "join sessions", "recording_summaries"]
                    .iter()
                    .any(|table| s.contains(table))
            })
            .count()
    };
    assert_eq!(
        history_tables(&with_history),
        history_tables(&without_history),
        "as many reads of the history tables with {HISTORY} ended sessions as with none"
    );

    // A writer that changes a row directly, as the recorder aggregator marks
    // a session `interrupted` when its recorder disconnects: the roster's row
    // check (every few seconds in a server) applies it, and the session
    // leaves the running list, as it did when every list read the rows.
    let interrupted = expected.iter().next().expect("a running session").clone();
    sqlx::query(
        "UPDATE sessions SET status = 'interrupted', \
         ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?",
    )
    .bind(&interrupted)
    .execute(db.pool())
    .await
    .expect("interrupt a session behind the store");
    let changed = ah_rest_server::roster::check_rows(harness.session_store.as_ref())
        .await
        .expect("the row check");
    assert_eq!(changed, 1, "the row check sees the one changed row");
    let (listed, _, _) = list_running(&harness, &key, &statements).await;
    expected.remove(&interrupted);
    assert_eq!(
        listed, expected,
        "the interrupted session left the running list"
    );

    // The same history listed through the store path (a status the roster
    // does not answer) does scan, which is what the roster removes: a guard
    // that the statement log sees the scans this test forbids.
    let mark = statements.len();
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions?status=completed&perPage=50",
            harness.rest_url
        ))
        .header("authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("list completed");
    assert_eq!(response.status().as_u16(), 200);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let store_path = statements.since(mark);
    log.line(format!(
        "store path (status=completed): {} statements",
        store_path.len()
    ));
    assert!(
        store_path.iter().any(|s| scans_history(s)),
        "the store path's history scan is visible to the statement log"
    );
}
