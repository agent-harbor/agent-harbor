// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Keyset pages of the session list (Hub Hot-Path Performance L4;
//! `specs/REST-Service/API.md` § List Sessions, `after`).
//!
//! A single-user hub that lists recordings (the production hub's shape) holds
//! 10,000 ended sessions, some started in the same second. A page 8,000
//! sessions in, asked for by its cursor, costs what the first page costs: the
//! same statements over the `sessions` table, returning as many rows (one
//! more, the keyset page's look-ahead), and each a search of the
//! organization's index, not a scan. Before L4 a page's statement read every
//! row before it (`LIMIT` its end), and the scope's `CAST(org_id AS TEXT)`
//! made every page scan and sort the whole table. The list's tail, walked by
//! each page's `nextPage`, holds every session once, in the list's order,
//! through a page boundary among same-second sessions, each page with the
//! whole list's `total`. A malformed cursor, or one with `page`, is refused
//! before anything is read.
//!
//! The statements and their rows are counted as the database driver ran
//! them, from sqlx's statement log (target `sqlx::query`), as
//! `tests/roster_running_list.rs` counts them.
//!
//! # Mocks
//!
//! None: a real server over real HTTP on a real SQLite database. The task
//! controller is the harness' test controller; no session is launched.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::{Database, PoolConfig};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::ConnectOptions as _;
use sqlx::Row as _;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

const HISTORY: usize = 10_000;
const PER_PAGE: usize = 200;
/// Sessions 9,395 to 9,404 start in the same second: the id orders them,
/// and a page boundary of the tail's walk (9,400) falls among them.
const TIED: std::ops::Range<usize> = 9_395..9_405;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-session-list-keyset");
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

/// One statement sqlx ran: its text as run and the rows it returned.
#[derive(Clone, Debug)]
struct Ran {
    sql: String,
    rows: u64,
}

/// Every statement sqlx logged (target `sqlx::query`), in the order they ran.
#[derive(Clone, Default)]
struct Statements(Arc<Mutex<Vec<Ran>>>);

impl Statements {
    fn len(&self) -> usize {
        self.0.lock().expect("statements").len()
    }

    fn since(&self, mark: usize) -> Vec<Ran> {
        self.0.lock().expect("statements")[mark..].to_vec()
    }
}

/// sqlx logs a statement short enough to be its own summary with an empty
/// `db.statement`: the text is the statement, else the summary.
#[derive(Default)]
struct Fields {
    statement: String,
    summary: String,
    rows: u64,
}

impl tracing::field::Visit for Fields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "db.statement" => self.statement = value.to_string(),
            "summary" => self.summary = value.to_string(),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "rows_returned" {
            self.rows = value;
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
        let mut fields = Fields::default();
        event.record(&mut fields);
        let text = if fields.statement.trim().is_empty() {
            &fields.summary
        } else {
            &fields.statement
        };
        self.0.lock().expect("statements").push(Ran {
            // sqlx pretty-prints a long statement: one line, no padding
            // inside parentheses.
            sql: text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("( ", "(")
                .replace(" )", ")"),
            rows: fields.rows,
        });
    }
}

/// Whether `ran` reads the session list's rows or count: the statements a
/// page's cost grows with if it grows with the history.
fn lists_sessions(ran: &Ran) -> bool {
    let sql = ran.sql.to_lowercase();
    sql.contains("from sessions where org_id = ?")
}

/// The statement's text without the keyset condition, which only a keyset
/// page has.
fn without_keyset(sql: &str) -> String {
    sql.replace(" AND started_at <= ? AND (started_at < ? OR id < ?)", "")
}

/// Turn the statement log on for both of `db`'s pools, and wait until it is
/// seen to work.
async fn log_statements(db: &Database, statements: &Statements) {
    for pool in [db.pool(), db.read_pool()] {
        let with_log = (*pool.connect_options())
            .clone()
            .log_statements(log::LevelFilter::Trace)
            .log_slow_statements(log::LevelFilter::Trace, Duration::from_secs(3600));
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
    let deadline = Instant::now() + Duration::from_secs(5);
    while !statements.since(0).iter().any(|ran| ran.sql.contains("statement_log_probe")) {
        assert!(
            Instant::now() < deadline,
            "the statement log is on: {} statements logged, the last {:?}",
            statements.len(),
            statements.since(statements.len().saturating_sub(3))
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// When session `index` started: one second apart, newest first, but the
/// [`TIED`] ones, which share the first one's second.
fn started_at(index: usize) -> DateTime<Utc> {
    let base = DateTime::parse_from_rfc3339("2026-11-20T00:00:00+00:00")
        .expect("base")
        .with_timezone(&Utc);
    let second = if TIED.contains(&index) {
        TIED.start
    } else {
        index
    };
    base - chrono::Duration::seconds(i64::try_from(second).expect("small"))
}

/// The ids in the list's order: newest first, the id deciding a tie.
fn expected_order() -> Vec<String> {
    let mut sessions = (0..HISTORY)
        .map(|index| (started_at(index), format!("history-{index:05}")))
        .collect::<Vec<_>>();
    sessions.sort_by(|left, right| right.cmp(left));
    sessions.into_iter().map(|(_, id)| id).collect()
}

/// Insert the history's ended sessions in one transaction, as the store
/// writes `startedAt` (`to_rfc3339`).
async fn insert_history(db: &Database) {
    let mut tx = db.pool().begin().await.expect("begin");
    for index in 0..HISTORY {
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at, ended_at) \
             VALUES (?, ?, 'completed', ?, ?)",
        )
        .bind(format!("history-{index:05}"))
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind(started_at(index).to_rfc3339())
        .bind((started_at(index) + chrono::Duration::minutes(1)).to_rfc3339())
        .execute(&mut *tx)
        .await
        .expect("insert a session row");
    }
    tx.commit().await.expect("commit");
}

/// Wait until no statement has been logged for `quiet`, at most `limit`.
async fn until_quiet(statements: &Statements, quiet: Duration, limit: Duration) {
    let deadline = Instant::now() + limit;
    let mut count = statements.len();
    let mut since = Instant::now();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = statements.len();
        if now != count {
            count = now;
            since = Instant::now();
        } else if since.elapsed() >= quiet {
            return;
        }
    }
}

struct Page {
    status: u16,
    body: Value,
    listed: Vec<Ran>,
}

/// `GET path`, with the session-list statements it ran.
async fn get(harness: &RestHarness, key: &str, path: &str, statements: &Statements) -> Page {
    until_quiet(
        statements,
        Duration::from_millis(300),
        Duration::from_secs(30),
    )
    .await;
    let mark = statements.len();
    let response = reqwest::Client::new()
        .get(format!("{}{path}", harness.rest_url))
        .header("authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("list");
    let status = response.status().as_u16();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let listed = statements.since(mark).into_iter().filter(lists_sessions).collect();
    Page {
        status,
        body,
        listed,
    }
}

/// `GET path`, without waiting for the server to go quiet or reading the
/// statement log.
async fn get_quickly(harness: &RestHarness, key: &str, path: &str) -> Page {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", harness.rest_url))
        .header("authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("list");
    let status = response.status().as_u16();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    Page {
        status,
        body,
        listed: Vec::new(),
    }
}

/// The cursor of the session at `position` in the list's order: the next
/// page starts after it. Its format is the server's
/// (`ah_rest_server::session_list_cursor`): unpadded base64url of `1`, the
/// start and the id, newline-separated.
fn cursor_after(position: usize) -> String {
    use base64::Engine as _;
    let id = &expected_order()[position];
    let index = id.trim_start_matches("history-").parse::<usize>().expect("an index");
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!("1\n{}\n{id}", started_at(index).to_rfc3339()))
}

/// SQLite's plan for `ran`, one line per step, with placeholder values bound
/// (the plan does not depend on them).
async fn plan(db: &Database, ran: &Ran) -> Vec<String> {
    let explain = format!("EXPLAIN QUERY PLAN {}", ran.sql);
    let binds = ran.sql.matches('?').count();
    let mut query = sqlx::query(&explain);
    for index in 0..binds {
        query = if ran.sql.ends_with("LIMIT ?") && index + 1 == binds {
            query.bind(201_i64)
        } else {
            query.bind(ah_local_db::DEFAULT_TENANT_ID)
        };
    }
    query
        .fetch_all(db.pool())
        .await
        .expect("explain")
        .iter()
        .map(|row| row.try_get::<String, _>("detail").expect("plan step"))
        .collect()
}

#[tokio::test]
async fn a_keyset_page_costs_what_the_first_page_costs() {
    let mut log = TestLog::new("a_keyset_page_costs_what_the_first_page_costs");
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
    insert_history(&db).await;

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

    let expected = expected_order();
    let ids = |page: &Page| {
        page.body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_string())
            .collect::<Vec<_>>()
    };
    let mut timed = |page: &Page, name: &str, elapsed: Duration| {
        log.line(format!(
            "{name}: {} items in {elapsed:?}, {} list statements",
            page.body["items"].as_array().map_or(0, Vec::len),
            page.listed.len()
        ));
        for ran in &page.listed {
            log.line(format!("  {} rows: {}", ran.rows, ran.sql));
        }
    };

    // The first page.
    let started = Instant::now();
    let first = get(
        &harness,
        &key,
        &format!("/api/v1/sessions?perPage={PER_PAGE}"),
        &statements,
    )
    .await;
    timed(&first, "first page", started.elapsed());
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["total"].as_u64(), Some(HISTORY as u64));
    assert_eq!(
        ids(&first),
        expected[..PER_PAGE].to_vec(),
        "the newest sessions"
    );
    let next = first.body["nextPage"].as_str().expect("a next page");
    assert!(
        next.contains("after="),
        "the next page is a keyset page: {next}"
    );

    // A page 8,000 sessions in, from the cursor of the session before it.
    let deep_start = HISTORY * 4 / 5;
    let started = Instant::now();
    let deep = get(
        &harness,
        &key,
        &format!(
            "/api/v1/sessions?after={}&perPage={PER_PAGE}",
            cursor_after(deep_start - 1)
        ),
        &statements,
    )
    .await;
    timed(&deep, "page 8,000 sessions in", started.elapsed());
    assert_eq!(deep.status, 200, "{}", deep.body);
    assert_eq!(
        deep.body["total"].as_u64(),
        Some(HISTORY as u64),
        "the whole list's total"
    );
    assert_eq!(
        ids(&deep),
        expected[deep_start..deep_start + PER_PAGE].to_vec()
    );

    // The two cost the same.
    let shape = |listed: &[Ran]| {
        let mut texts = listed.iter().map(|ran| without_keyset(&ran.sql)).collect::<Vec<_>>();
        texts.sort();
        texts
    };
    assert_eq!(
        shape(&deep.listed),
        shape(&first.listed),
        "the same statements"
    );
    let rows = |listed: &[Ran]| listed.iter().map(|ran| ran.rows).sum::<u64>();
    assert!(
        rows(&deep.listed) <= rows(&first.listed) + 1,
        "a deep page returns the first page's rows (and the look-ahead): {} against {}",
        rows(&deep.listed),
        rows(&first.listed)
    );
    for ran in first.listed.iter().chain(deep.listed.iter()) {
        let steps = plan(&db, ran).await;
        log.line(format!("plan of {}: {steps:?}", ran.sql));
        assert!(
            steps.iter().all(|step| !step.starts_with("SCAN sessions")),
            "no scan of the sessions table: {}\n{steps:#?}",
            ran.sql
        );
        assert!(
            !steps.iter().any(|step| step == "USE TEMP B-TREE FOR ORDER BY"),
            "no sort of the organization's sessions: {}\n{steps:#?}",
            ran.sql
        );
    }

    // The list's tail, walked by nextPage from 9,000 sessions in: every
    // session once, in order, through the same-second ties a page boundary
    // cuts, and no next page after the last.
    let tail_start = HISTORY - 5 * PER_PAGE;
    let mut walked = Vec::new();
    let mut path = Some(format!(
        "/api/v1/sessions?after={}&perPage={PER_PAGE}",
        cursor_after(tail_start - 1)
    ));
    let mut pages = 0;
    while let Some(next) = path.take() {
        let page = get_quickly(&harness, &key, &next).await;
        assert_eq!(page.status, 200, "{next}: {}", page.body);
        assert_eq!(page.body["total"].as_u64(), Some(HISTORY as u64), "{next}");
        walked.extend(ids(&page));
        path = page.body["nextPage"].as_str().map(str::to_string);
        pages += 1;
        assert!(pages <= 6, "the walk ends");
    }
    assert_eq!(
        walked,
        expected[tail_start..].to_vec(),
        "the tail, in order, ties by id"
    );

    // A cursor is checked before anything is read.
    for refused in [
        "/api/v1/sessions?after=not-a-cursor",
        "/api/v1/sessions?after=&perPage=50",
    ] {
        let page = get(&harness, &key, refused, &statements).await;
        assert_eq!(page.status, 400, "{refused}: {}", page.body);
        assert!(page.listed.is_empty(), "{refused} reads no session");
    }
    let cursor = first_next_cursor(&harness, &key, &statements).await;
    let with_page = get(
        &harness,
        &key,
        &format!("/api/v1/sessions?page=2&after={cursor}"),
        &statements,
    )
    .await;
    assert_eq!(with_page.status, 400, "after with page: {}", with_page.body);
    assert!(
        with_page.listed.is_empty(),
        "after with page reads no session"
    );
}

/// The cursor the first page's nextPage names.
async fn first_next_cursor(harness: &RestHarness, key: &str, statements: &Statements) -> String {
    let page = get(
        harness,
        key,
        &format!("/api/v1/sessions?perPage={PER_PAGE}"),
        statements,
    )
    .await;
    let next = page.body["nextPage"].as_str().expect("a next page").to_string();
    let query = next.split_once('?').expect("a query").1;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == "after")
        .expect("an after cursor")
        .1
        .into_owned()
}
