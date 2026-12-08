// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub refuses the event stream of a session it does not serve cheaply
//! (M2f of the Status Row plan; LLM-Request-Capture.md LRC-AREQ1,
//! "Reconnecting to the hub's stream").
//!
//! A recorder retries a refused session for as long as it wants records, so
//! the hub answers many `404`s on `GET /api/v1/sessions/{id}/events`. On the
//! fleet hub (2026-12-02, 06:33-07:33Z) about 1,270 slow ones an hour each
//! spent 2-4 s, 89-94 % of their time, waiting for a database connection,
//! with 4 pool acquisitions, starving other routes. A refusal must be decided
//! with at most one pooled connection.
//!
//! No mocks: a real server (`RestHarness`: the real router and middleware, a
//! real database), and the hub's own acquisition accounting
//! (`ah_hub_db_pool_acquire_duration_seconds`, fed by
//! `ah_logging::hub_perf::pool_acquire_layer` from `sqlx`'s acquisition
//! events, as the production subscriber feeds it). nextest runs each test in
//! its own process, so the counts are this test's alone.

use std::sync::Arc;

use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

/// Pooled-connection acquisitions of `pool` (`main` or `read`) attributed
/// to API requests so far.
fn pool_acquisitions(pool: &str) -> u64 {
    ah_hub_metrics::hub()
        .db_pool_acquire_duration_seconds
        .with(&[pool, ah_hub_metrics::context::REQUEST_API])
        .count()
}

/// Pooled-connection acquisitions attributed to API requests so far.
fn request_acquisitions() -> u64 {
    pool_acquisitions("main") + pool_acquisitions("read")
}

/// The acquisitions one `GET` of `path` makes, and its status.
async fn acquisitions_of(server: &RestHarness, path: &str) -> (u64, reqwest::StatusCode) {
    let before = request_acquisitions();
    let response = reqwest::Client::new()
        .get(format!("{}{path}", server.rest_url))
        .header("authorization", server.gui_authorization())
        .header("accept", "text/event-stream")
        .send()
        .await
        .expect("the request is answered");
    let status = response.status();
    // The request is over once its body is: a refusal's body is short.
    if !status.is_success() {
        let _ = response.bytes().await;
    }
    (request_acquisitions() - before, status)
}

#[tokio::test(flavor = "multi_thread")]
async fn refusing_an_unserved_session_stream_takes_at_most_one_connection() {
    // The statements each request runs, in a log file printed on failure, so
    // a failing count names the reads behind it (AGENTS.md: test logs go to
    // a file).
    // Under target/ (`CARGO_TARGET_TMPDIR`), which outlives the test runner's
    // private temporary directory.
    let log_path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "session_events_refusal_cost-{}.log",
        std::process::id()
    ));
    let log_file = std::fs::File::create(&log_path).expect("create the test log");
    let statements = tracing_subscriber::fmt::layer()
        .with_writer(std::sync::Mutex::new(log_file))
        .with_ansi(false)
        .with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::DEBUG)
                .with_target("refusal_cost", tracing::Level::INFO)
                .with_target("ah_rest_server", tracing::Level::DEBUG)
                .with_target("ah_local_db", tracing::Level::DEBUG),
        );
    let _ = tracing_subscriber::registry()
        .with(ah_logging::hub_perf::pool_acquire_layer())
        .with(statements)
        .try_init();
    // A SQLite file database, as the hub's: only a file database has a read
    // pool apart from the main pool (`Database::read_pool`; on an in-memory
    // database and on PostgreSQL the two are one, so every acquisition would
    // count as the main pool's).
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Arc::new(
        ah_local_db::Database::open_sqlite_path(
            &dir.path().join("hub.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("open the hub database"),
    );
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind"),
        api_key: None,
        enable_cors: true,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp bind"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    let server = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        config,
        db,
    )
    .await;
    let unknown = "/api/v1/sessions/0b9b5b1e-1c6a-4c4f-9d0e-6a1c2b3d4e5f/events";

    // Warm the server's caches (credentials, the caller's team) once, with
    // another unknown id: the hub remembers an id found to be no session for
    // 30 s (`unknown_sessions`, HF4), and a recorder's retries come minutes
    // apart (LRC-AREQ1's back-off), so the refusal measured is a first lookup.
    let _ = acquisitions_of(
        &server,
        "/api/v1/sessions/7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f/events",
    )
    .await;

    // Vacuity guard: the accounting sees a request that reads the database.
    let existing = server.create_session().await;
    let (read, status) = acquisitions_of(&server, &format!("/api/v1/sessions/{existing}")).await;
    assert!(
        status.is_success(),
        "the existing session is served: {status}"
    );
    assert!(
        read >= 1,
        "reading a session acquires a connection, so the count works"
    );

    tracing::info!(target: "refusal_cost", "BEGIN the refused request");
    let main_before = pool_acquisitions("main");
    let (refused, status) = acquisitions_of(&server, unknown).await;
    let main_refused = pool_acquisitions("main") - main_before;
    tracing::info!(target: "refusal_cost", "END the refused request ({refused} acquisitions)");
    assert_eq!(
        status,
        reqwest::StatusCode::NOT_FOUND,
        "an unserved session's stream is refused"
    );
    assert!(
        refused <= 1,
        "the refusal of an unserved session's stream takes at most one pooled connection; \
         it took {refused} (statements: {})",
        log_path.display()
    );
    // The one connection is the read pool's: the main pool's writers are
    // what the production hub's refusals queued behind (hub-perf-lead,
    // 2026-12-03: about 4 main-pool acquisitions and 10-20 s each).
    assert_eq!(
        main_refused, 0,
        "the refusal takes no main-pool connection; it took {main_refused}"
    );
    server.shutdown();
}

/// The status of `GET /api/v1/sessions/{id}/events` for `id`.
async fn events_status(server: &RestHarness, id: &str) -> reqwest::StatusCode {
    acquisitions_of(server, &format!("/api/v1/sessions/{id}/events")).await.1
}

/// A single-user server's legacy sessions keep being served by the one-read
/// lookup: an id with no session row whose events the database stores is a
/// session (the store's in-memory caches do not know it, so the database
/// read is what finds it); the control, an id with nothing, is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_session_with_only_stored_events_is_still_served() {
    let server = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let id = format!("legacy-events-{}", uuid::Uuid::new_v4());
    let event = ah_rest_api_contract::SessionEvent::status(
        ah_rest_api_contract::SessionStatus::Completed,
        1,
    );
    let (kind, payload) =
        ah_rest_api_contract::durable_session_event(&event).expect("the stored form");
    ah_local_db::SessionEventStore::new(server.db.pool())
        .append(&id, &kind, Some(&payload))
        .await
        .expect("store the legacy event");

    assert_ne!(
        events_status(&server, &id).await,
        reqwest::StatusCode::NOT_FOUND,
        "a session with only stored events is served"
    );
    let nothing = format!("legacy-nothing-{}", uuid::Uuid::new_v4());
    assert_eq!(
        events_status(&server, &nothing).await,
        reqwest::StatusCode::NOT_FOUND
    );
    server.shutdown();
}

/// The same for a recording known only to the recordings index: an id with no
/// session row whose index row names its recording is a session.
#[tokio::test(flavor = "multi_thread")]
async fn a_legacy_session_with_only_a_recordings_index_row_is_still_served() {
    let recordings = tempfile::tempdir().expect("recordings dir");
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind"),
        api_key: None,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..ah_rest_server::ServerConfig::default()
    };
    let server = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let id = format!("legacy-index-{}", uuid::Uuid::new_v4());
    let path = ah_rest_server::ahr_events::events_ahr_path(recordings.path(), &id);
    ah_local_db::RecordingsIndexStore::new(server.db.pool())
        .ensure_row(&id, &path.to_string_lossy())
        .await
        .expect("index the legacy recording");

    assert_ne!(
        events_status(&server, &id).await,
        reqwest::StatusCode::NOT_FOUND,
        "a session known to the recordings index is served"
    );
    server.shutdown();
}
