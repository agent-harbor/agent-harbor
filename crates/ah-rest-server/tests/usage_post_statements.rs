// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The remote proxy's usage post reads the launchers of all its sessions in
//! one statement (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`;
//! M2c of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! A batch of 50 sessions (20 the hub holds rows for, 19 launched by Alice
//! and 1 by Bob, and 30 it holds none for) is posted by a real proxy service
//! token, over real HTTP, to the real `ah-rest-server` on its real SQLite
//! database. The statements are counted as the database driver ran them:
//! sqlx's own statement log (target `sqlx::query`, one event per executed
//! statement), which the test turns on for the hub's pools (the shared one
//! and the read pool) before the server starts. The post must run exactly one launcher statement and none of the
//! per-session reads a lookup per session made (the session row, its launch
//! parameters, its team scope, its handle, its direct registration).
//!
//! # Mocks
//!
//! None. The only test-side intervention is the statement log: the pools'
//! connect options are changed to log statements, and the connections opened
//! before that are closed so every connection the server uses logs. Counting
//! inside the handler would trust the code under test.
//!
//! The test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_local_db::{Database, PoolConfig};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::ConnectOptions as _;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-usage-post-statements");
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

/// Every statement sqlx logged (target `sqlx::query`), its summary and SQL
/// with whitespace collapsed and lowercased, in the order they ran.
#[derive(Clone, Default)]
struct Statements(Arc<Mutex<Vec<String>>>);

impl Statements {
    fn snapshot(&self) -> Vec<String> {
        self.0.lock().expect("statements").clone()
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

/// The per-session reads a lookup of one session's launcher ran before the
/// batch lookup: the session row (`DbSessionStore::get`), its launch
/// parameters, its team scope, the single-session launcher join, its handle,
/// its direct registration.
const PER_SESSION_READS: [&str; 6] = [
    "from sessions where id = ?",
    "from task_launch_params where session_id = ?",
    "select cast(team_id as text) from sessions",
    "left join tasks t on t.id = s.task_id where s.id = ?",
    "from session_handles",
    "from direct_sessions where org_id = ? and session_id = ?",
];

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[tokio::test]
async fn a_usage_batch_reads_its_sessions_launchers_in_one_statement() {
    let mut log = TestLog::new("a_usage_batch_reads_its_sessions_launchers_in_one_statement");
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
    let db = Database::open_sqlite_path(
        &dir.path().join("hub.sqlite"),
        &PoolConfig {
            min_connections: 0,
            max_connections: 4,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open the hub database");
    // Both pools the server reads through: the shared one and the read pool
    // (`Database::read_pool`). Their options turn both logs off, the
    // slow-statement one with a zero threshold: every statement would count
    // as slow and be logged at that log's level, off. Raise the threshold so
    // every statement is logged by the ordinary log, and close the
    // connections opened before: the pools open new ones, with the log.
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
    // sqlx logs a statement when its worker drops the finished statement,
    // which can be just after the caller has its result.
    let logged = |statements: &Statements, needle: &str| {
        statements.snapshot().iter().any(|text| text.contains(needle))
    };
    let probe_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(logged(&statements, "statement_log_probe")
        && logged(&statements, "read_pool_log_probe"))
    {
        assert!(
            std::time::Instant::now() < probe_deadline,
            "the statement log is on"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
    let alice_key = format!("alice-key-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(owner_key.clone()),
        api_keys: Some(HashMap::from([(alice_key.clone(), "alice".to_string())])),
        jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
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
        Arc::new(db),
    )
    .await;
    let client = reqwest::Client::new();
    let llm_proxy = |path: &str| format!("{}/api/v1/llm-proxy{path}", harness.rest_url);
    let created = |response: reqwest::Response| async move {
        assert_eq!(response.status().as_u16(), 201, "created");
        response.json::<Value>().await.expect("JSON")["token"]
            .as_str()
            .expect("token")
            .to_string()
    };
    let service = created(
        client
            .post(llm_proxy("/service-tokens"))
            .header("authorization", format!("ApiKey {owner_key}"))
            .json(&json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}))
            .send()
            .await
            .expect("mint"),
    )
    .await;
    let device = uuid::Uuid::new_v4().simple().to_string();
    let device_token = created(
        client
            .post(llm_proxy("/device-tokens"))
            .header("authorization", format!("ApiKey {alice_key}"))
            .json(&json!({"device_id": device, "label": "alice's device"}))
            .send()
            .await
            .expect("issue"),
    )
    .await;

    // 20 sessions with rows, the last one launched by Bob; 30 without.
    let mut sessions = Vec::new();
    for index in 0..20 {
        let session = harness
            .session_store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let launcher = if index == 19 { "bob" } else { "alice" };
        let task = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO tasks (id, prompt, status, created_by_user_id) \
             VALUES (?, 'usage test', 'running', ?)",
        )
        .bind(&task)
        .bind(launcher)
        .execute(harness.db.pool())
        .await
        .expect("the session's task");
        let linked = sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
            .bind(&task)
            .bind(&session)
            .execute(harness.db.pool())
            .await
            .expect("link the task");
        assert_eq!(linked.rows_affected(), 1, "the session has a row");
        sessions.push(session);
    }
    for index in 0..30 {
        sessions.push(format!("ses-rowless-{index}"));
    }
    let items: Vec<Value> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| {
            json!({
                "capture_session_id": "cs-statements",
                "ah_session_id": session,
                "device_id": device,
                "token_sha256": sha256_hex(&device_token),
                "record": {"requestId": format!("req-statements-{index}"), "role": "main",
                    "model": "m", "estimated": false, "source": "remote-proxy",
                    "sessionId": session, "startedAtMs": 1, "completedAtMs": 2, "timestamp": 0},
            })
        })
        .collect();

    // Let the work the session creations started settle, so the statements
    // counted below are the post's: wait for a second with no statement.
    let settle_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut seen = statements.snapshot().len();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let now = statements.snapshot().len();
        if now == seen {
            break;
        }
        assert!(
            tokio::time::Instant::now() < settle_deadline,
            "the hub's database never went quiet"
        );
        seen = now;
    }
    let before = statements.snapshot().len();
    let response = client
        .post(llm_proxy("/usage"))
        .header("authorization", format!("Bearer {service}"))
        .json(&json!({ "items": items }))
        .send()
        .await
        .expect("usage post");
    assert_eq!(response.status().as_u16(), 200, "the usage post");
    let answer: Value = response.json().await.expect("answer");
    // The post's last statements may be logged just after its answer: wait
    // for half a second with no new statement.
    let mut seen = statements.snapshot().len();
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let now = statements.snapshot().len();
        if now == seen {
            break;
        }
        seen = now;
    }
    let during: Vec<String> = statements.snapshot()[before..].to_vec();
    for statement in &during {
        log.line(statement);
    }
    log.line(format!("answer: {answer}"));

    // The lookup decided: Bob's session refuses Alice's record, every other
    // session takes it.
    assert_eq!(
        (answer["accepted"].clone(), answer["refused"].clone()),
        (json!(49), json!(1)),
        "the launchers were read"
    );
    let launcher_statements =
        during.iter().filter(|text| text.contains("as task_launcher")).count();
    assert_eq!(
        launcher_statements, 1,
        "one launcher statement for 50 sessions: {during:#?}"
    );
    let per_session: Vec<&String> = during
        .iter()
        .filter(|text| PER_SESSION_READS.iter().any(|shape| text.contains(shape)))
        .collect();
    assert!(
        per_session.is_empty(),
        "no per-session read: {per_session:#?}"
    );
}
