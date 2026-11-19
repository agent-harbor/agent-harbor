// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The hub answers the remote proxy's usage post while it is busy writing
//! (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`, "The hub
//! answers in time"; M2c of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! SQLite has one writer at a time. A writer that waits for the write lock
//! (up to `busy_timeout`, 60 s) keeps the pooled connection it waits on, so a
//! long write transaction leaves the shared pool with no idle connection, and
//! every read through that pool waits too (Fleet-Session-Archive FSA13). The
//! usage post read each session's launcher through that pool, several reads
//! per session, and so took as long as the hub's longest write. Here a write
//! transaction holds SQLite's write lock for 8 s while writers waiting on it
//! hold every connection of the shared pool, and a usage post of a batch of
//! sessions with and without rows must still answer within
//! `USAGE_POST_SLOW` (2 s), with its launchers read.
//!
//! # Mocks
//!
//! None. The real `ah-rest-server` runs in-process through `RestHarness` on
//! its real SQLite file, and the post is real HTTP with a real proxy service
//! token. The write load is real: a transaction that holds the write lock on
//! a connection of its own, and writers waiting behind it on every
//! connection of the server's shared pool, as a session import's long
//! writes did on the fleet hub. Only its length is chosen by the test.
//!
//! The test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_local_db::{Database, PoolConfig};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::Connection as _;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-usage-post-contention");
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

/// Connections of the server's shared pool.
const POOL: u32 = 4;
/// How long the write lock is held.
const WRITE_HELD: Duration = Duration::from_secs(8);
/// The hub's slow threshold for a usage post
/// (`ah_rest_server::handlers::llm_proxy::USAGE_POST_SLOW`).
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_usage_post_answers_while_writers_hold_the_shared_pool() {
    let mut log = TestLog::new("a_usage_post_answers_while_writers_hold_the_shared_pool");
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("hub.sqlite");
    let db = Arc::new(
        Database::open_sqlite_path(
            &path,
            &PoolConfig {
                min_connections: 1,
                max_connections: POOL,
                ..PoolConfig::default()
            },
        )
        .await
        .expect("open the hub database"),
    );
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
        Arc::clone(&db),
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

    // Two sessions with rows (Alice's and Bob's) and one without.
    let mut sessions = Vec::new();
    for launcher in ["alice", "bob"] {
        let session = harness
            .session_store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let task = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO tasks (id, prompt, status, created_by_user_id) \
             VALUES (?, 'usage test', 'running', ?)",
        )
        .bind(&task)
        .bind(launcher)
        .execute(db.pool())
        .await
        .expect("the session's task");
        sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
            .bind(&task)
            .bind(&session)
            .execute(db.pool())
            .await
            .expect("link the task");
        sessions.push(session);
    }
    sessions.push("ses-contention-rowless".to_string());

    // The long write: SQLite's write lock, held on a connection of its own.
    let options =
        sqlx::sqlite::SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .expect("options");
    let mut writer = sqlx::SqliteConnection::connect_with(&options).await.expect("writer");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut writer)
        .await
        .expect("take the write lock");
    // Writers waiting behind it, one on every connection of the shared pool.
    let mut waiting = Vec::new();
    for _ in 0..POOL {
        let pool = db.pool().clone();
        waiting.push(tokio::spawn(async move {
            let mut connection = pool.acquire().await.expect("a pooled connection");
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut *connection)
                .await
                .expect("the write lock, eventually");
            sqlx::query("COMMIT").execute(&mut *connection).await.expect("commit");
        }));
    }
    let drained = Instant::now();
    while db.pool().size() < POOL || db.pool().num_idle() > 0 {
        assert!(
            drained.elapsed() < Duration::from_secs(10),
            "the waiting writers hold the pool"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Vacuity guard: a read through the shared pool waits now.
    assert!(
        tokio::time::timeout(Duration::from_millis(500), db.pool().acquire())
            .await
            .is_err(),
        "the shared pool has no idle connection"
    );
    let release_at = Instant::now() + WRITE_HELD;

    let items: Vec<Value> = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| {
            json!({
                "capture_session_id": "cs-contention",
                "ah_session_id": session,
                "device_id": device,
                "token_sha256": sha256_hex(&device_token),
                "record": {"requestId": format!("req-contention-{index}"), "role": "main",
                    "model": "m", "estimated": false, "source": "remote-proxy",
                    "sessionId": session, "startedAtMs": 1, "completedAtMs": 2, "timestamp": 0},
            })
        })
        .collect();
    let posted = Instant::now();
    let response = tokio::time::timeout(
        WRITE_HELD,
        client
            .post(llm_proxy("/usage"))
            .header("authorization", format!("Bearer {service}"))
            .json(&json!({ "items": items }))
            .send(),
    )
    .await;
    let latency = posted.elapsed();
    log.line(format!(
        "usage post answered after {latency:?}: {response:?}"
    ));

    // Release the write lock whatever happened, so nothing waits on it.
    tokio::time::sleep_until(tokio::time::Instant::from_std(release_at)).await;
    sqlx::query("COMMIT")
        .execute(&mut writer)
        .await
        .expect("release the write lock");
    for task in waiting {
        task.await.expect("the waiting writer finished");
    }

    let response = response
        .expect("the post answered while the write lock was held")
        .expect("usage post");
    assert_eq!(response.status().as_u16(), 200, "the usage post");
    let answer: Value = response.json().await.expect("answer");
    log.line(format!("answer: {answer}"));
    assert!(
        latency < ANSWER_WITHIN,
        "the post answered in {latency:?}, within {ANSWER_WITHIN:?}, while writers held the pool"
    );
    // The launchers were read: Bob's session refuses Alice's record.
    assert_eq!(
        (answer["accepted"].clone(), answer["refused"].clone()),
        (json!(2), json!(1)),
        "the launchers decided"
    );
}
