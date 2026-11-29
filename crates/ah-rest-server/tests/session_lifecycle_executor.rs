// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The session lifecycle feed names a session's executor when a change is
//! published, not per frame and follower (Hub Hot-Path Performance L9;
//! `specs/REST-Service/API.md` § Session lifecycle feed).
//!
//! Five followers hold `GET /api/v1/session-lifecycle/events` on a real
//! server and database. A session is created, then placed on an executor
//! (as `crate::hosted_placement` reports a placement to the journal). Every
//! follower receives the placement as a `session_status_changed` frame with
//! its status unchanged and the executor. While the frames are delivered, no
//! statement reads the executor placements or a session's team: before L9,
//! each frame of each follower read `hosted_executor_assignments` (and a
//! team scope for a record without one).
//!
//! The statements are counted as the database driver ran them, from sqlx's
//! statement log (target `sqlx::query`), as `tests/roster_running_list.rs`
//! counts them.
//!
//! # Mocks
//!
//! None but the placement's report, made through the journal's own entry
//! point (the placement itself needs an enrolled executor).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::{Database, PoolConfig};
use ah_rest_api_contract::{SessionLifecycleEvent, SessionLifecycleKind, SessionStatus};
use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt;
use sqlx::ConnectOptions as _;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

const API_KEY: &str = "lifecycle-executor-fixture-key";
const FEED: &str = "/api/v1/session-lifecycle/events";
const FOLLOWERS: usize = 5;

/// Every statement sqlx logged (target `sqlx::query`), lowercased.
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
    while !statements.since(0).iter().any(|text| text.contains("statement_log_probe")) {
        assert!(Instant::now() < deadline, "the statement log is on");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The next lifecycle frame (keep-alives skipped), within five seconds.
async fn next_lifecycle(stream: &mut EventStream) -> SessionLifecycleEvent {
    let event: SseEvent = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match stream.next().await {
                Some(Ok(SseItem::Event(event))) if event.event.as_deref() == Some("lifecycle") => {
                    return event;
                }
                Some(Ok(_)) => {}
                other => panic!("the feed ended: {other:?}"),
            }
        }
    })
    .await
    .expect("a lifecycle frame within 5 s");
    serde_json::from_str(&event.data).expect("a lifecycle frame")
}

/// Whether `statement` looks up a session's executor or team, as the feed
/// did per frame before L9.
fn looks_up_executor_or_team(statement: &str) -> bool {
    statement.contains("hosted_executor_assignments")
        || (statement.contains("from sessions") && statement.contains("team_id"))
}

/// The statement log, installed once for this binary (sqlx's statements run
/// on its worker threads, so the subscriber is global).
fn statement_log() -> Statements {
    static LOG: std::sync::OnceLock<Statements> = std::sync::OnceLock::new();
    LOG.get_or_init(|| {
        let statements = Statements::default();
        let subscriber = tracing_subscriber::registry().with(
            statements.clone().with_filter(
                tracing_subscriber::filter::Targets::new()
                    .with_target("sqlx::query", tracing::Level::TRACE),
            ),
        );
        tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");
        statements
    })
    .clone()
}

/// A hub database at `path`, its statements logged.
async fn logged_database(path: &std::path::Path, statements: &Statements) -> Arc<Database> {
    let db = Arc::new(
        Database::open_sqlite_path(
            path,
            &PoolConfig {
                min_connections: 0,
                max_connections: 4,
                ..PoolConfig::default()
            },
        )
        .await
        .expect("open the hub database"),
    );
    log_statements(&db, statements).await;
    db
}

fn config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

#[tokio::test]
async fn a_lifecycle_frame_names_the_executor_without_a_lookup() {
    let statements = statement_log();
    let dir = tempfile::tempdir().expect("temp dir");
    let db = logged_database(&dir.path().join("hub.sqlite"), &statements).await;
    let harness = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        config(),
        Arc::clone(&db),
    )
    .await;
    let api =
        RestClient::from_url(&harness.rest_url, AuthConfig::with_api_key(API_KEY)).expect("client");

    let mut followers = Vec::new();
    for _ in 0..FOLLOWERS {
        followers.push(api.open_event_stream(FEED).await.expect("open the feed"));
    }
    let id = harness.create_session().await;
    for follower in &mut followers {
        let created = next_lifecycle(follower).await;
        assert_eq!(
            (created.kind, created.session_id.as_str()),
            (SessionLifecycleKind::SessionCreated, id.as_str())
        );
        assert_eq!(created.executor, None, "not placed yet");
    }

    // The session is placed on an executor after it was created.
    let journal = harness.session_store.session_lifecycle().expect("a journal");
    let mark = statements.len();
    journal.executor_placed(&id, "exec-a");
    for follower in &mut followers {
        let placed = next_lifecycle(follower).await;
        assert_eq!(placed.kind, SessionLifecycleKind::SessionStatusChanged);
        assert_eq!(placed.session_id, id);
        assert_eq!(
            placed.status,
            SessionStatus::Queued,
            "the status is unchanged"
        );
        assert_eq!(placed.previous_status, Some(SessionStatus::Queued));
        assert_eq!(placed.executor.as_deref(), Some("exec-a"));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let lookups = statements
        .since(mark)
        .into_iter()
        .filter(|statement| looks_up_executor_or_team(statement))
        .collect::<Vec<_>>();
    assert!(
        lookups.is_empty(),
        "{FOLLOWERS} frames looked up no executor or team: {lookups:#?}"
    );

    // The next status change keeps naming it.
    harness.set_session_status(&id, SessionStatus::Running).await;
    for follower in &mut followers {
        let running = next_lifecycle(follower).await;
        assert_eq!(running.status, SessionStatus::Running);
        assert_eq!(running.executor.as_deref(), Some("exec-a"));
    }
    harness.shutdown();
}

/// The start of a hub reads the active sessions' owning teams in a number of
/// statements that does not grow with them (production's hub restarts under load):
/// the roster's seed read each one's team with a statement of its own.
#[tokio::test]
async fn a_start_reads_the_active_sessions_teams_in_one_statement() {
    let statements = statement_log();
    let mut team_reads = Vec::new();
    for active in [20_usize, 200] {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = logged_database(&dir.path().join("hub.sqlite"), &statements).await;
        let mut tx = db.pool().begin().await.expect("begin");
        for index in 0..active {
            sqlx::query(
                "INSERT INTO sessions (id, org_id, status, started_at) \
                 VALUES (?, ?, 'running', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            )
            .bind(format!("active-{index:04}"))
            .bind(ah_local_db::DEFAULT_TENANT_ID)
            .execute(&mut *tx)
            .await
            .expect("insert an active session");
        }
        tx.commit().await.expect("commit");
        let mark = statements.len();
        // The harness seeds the roster before it serves, as a start does.
        let harness = RestHarness::start_with_config_and_database(
            Arc::new(TestTaskController::new()),
            config(),
            Arc::clone(&db),
        )
        .await;
        let topics = harness.session_store.active_sessions().expect("the store keeps topics");
        assert!(topics.roster.is_seeded(), "the roster is seeded");
        assert_eq!(topics.len(), active, "every active session is entered");
        let reads = statements
            .since(mark)
            .into_iter()
            .filter(|statement| {
                statement.contains("from sessions") && statement.contains("team_id")
            })
            .count();
        team_reads.push((active, reads));
        harness.shutdown();
    }
    assert_eq!(
        team_reads[0].1, team_reads[1].1,
        "the teams' reads do not grow with the active sessions (one per session before): {team_reads:?}"
    );
    assert!(team_reads[1].1 <= 2, "{team_reads:?}");
}
