// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M20: the refusal rules of the daemon's upstream
//! (`ah_server::direct_upstream`), against a loopback stand-in that answers
//! the way a server does when it lost a session or refuses one.
//!
//! The happy path, outages and restarts are measured against a real
//! `ah server start` hub in `crates/ah-cli/tests/direct_sessions_reach_hub_m20.rs`;
//! what a real hub never does on purpose — forget a session on every append,
//! or refuse one outright — is staged here.
//!
//! Each test writes its tracing output to its own log file and prints the path
//! and size only on failure.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, SessionEvent, SessionStatus,
};
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, outbox_path, read_outbox,
};
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-direct-upstream-{name}-{}-{}.log",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        Self {
            path,
            _guard: guard,
        }
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A session that is always running, with no terminal and no diff.
struct RunningSessions;

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for RunningSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            status: SessionStatus::Running,
            started_at: None,
            ended_at: None,
        })
    }
    async fn diff(&self, _session_id: &str) -> DaemonDiffAnswer {
        DaemonDiffAnswer {
            status: 404,
            body: serde_json::Value::Null,
        }
    }
    async fn logs(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        DaemonDiffAnswer {
            status: 404,
            body: serde_json::Value::Null,
        }
    }
    async fn files(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_metadata(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_content(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn file_diff(
        &self,
        _session_id: &str,
        _path: &str,
        _query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        not_found()
    }
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        Err("no terminal".to_string())
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

#[derive(Default)]
struct Counts {
    registrations: AtomicUsize,
    appends: AtomicUsize,
}

/// A stand-in server: healthy, a pool stream, a reverse stream that never
/// sends anything, registrations accepted, and every append answered
/// `append_status`.
async fn start_server(append_status: StatusCode, counts: Arc<Counts>) -> String {
    let registrations = counts.clone();
    let appends = counts;
    let idle_sse = || async {
        let stream = futures_util::stream::pending::<Result<Event, Infallible>>();
        Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
    };
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(move || {
                let counts = registrations.clone();
                async move {
                    counts.registrations.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::CREATED,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(move || {
                let counts = appends.clone();
                async move {
                    counts.appends.fetch_add(1, Ordering::SeqCst);
                    append_status.into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

fn pool_for(url: Option<&str>) -> ServerConnectionPool {
    let config = ServerPoolConfig {
        probe_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    };
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let mut catalog = BTreeMap::new();
    if let Some(url) = url {
        catalog.insert(
            "hub".to_string(),
            ServerEntry {
                url: url.to_string(),
                auth_mode: ServerAuthMode::Header,
                api_key: None,
                api_key_file: None,
                user_id: None,
                enabled: true,
            },
        );
    }
    pool.reconcile(&catalog);
    pool
}

fn write_events(recordings: &Path, session_id: &str, count: u32) {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    for i in 0..count {
        let event = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("line {i}"),
            None,
            1_700_000_000_000 + u64::from(i),
        );
        registry.write_event(session_id, &event, i).expect("write an event");
    }
    registry.flush_session(session_id);
}

fn fast_config() -> DirectUpstreamConfig {
    DirectUpstreamConfig {
        poll_interval: Duration::from_millis(50),
        max_backoff: Duration::from_millis(200),
        ..DirectUpstreamConfig::default()
    }
}

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    condition()
}

/// A server that answers every append `404` lost the session each time: the
/// daemon registers it again, at most `max_reregistrations` times, then gives
/// that session's upload up and sends nothing more.
#[tokio::test(flavor = "current_thread")]
async fn a_session_the_server_keeps_losing_is_registered_again_a_bounded_number_of_times() {
    let _log = TestLog::new("bounded-reregistration");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::NOT_FOUND, counts.clone()).await;
    write_events(tmp.path(), "s-lost", 3);
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    // Wait for the pool to list the server, so the outbox is created for it.
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-lost");

    let max = DirectUpstreamConfig::default().max_reregistrations as usize;
    let given_up = wait_until(Duration::from_secs(20), || {
        read_outbox(tmp.path(), "s-lost", "hub").is_some_and(|o| o.abandoned.is_some())
    })
    .await;
    assert!(given_up, "the upload is given up after the bound");
    assert_eq!(
        counts.registrations.load(Ordering::SeqCst),
        max + 1,
        "the first registration and {max} more"
    );
    assert_eq!(counts.appends.load(Ordering::SeqCst), max + 1);
    // Nothing more is sent for it.
    let appends = counts.appends.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(counts.appends.load(Ordering::SeqCst), appends);
    upstream.shutdown();
    pool.shutdown();
}

/// A refusal other than "unknown session" (`403`: the server does not take
/// this machine's upload of the session) ends the upload at once: no
/// re-registration, no retry.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_upload_ends_at_once() {
    let _log = TestLog::new("refused-upload");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::FORBIDDEN, counts.clone()).await;
    write_events(tmp.path(), "s-refused", 2);
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-refused");
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), "s-refused", "hub").is_some_and(|o| o.abandoned.is_some())
        })
        .await
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(counts.registrations.load(Ordering::SeqCst), 1);
    assert_eq!(counts.appends.load(Ordering::SeqCst), 1);
    upstream.shutdown();
    pool.shutdown();
}

/// A daemon with no connected server owes no server anything: a session that
/// registers with it leaves no outbox, and nothing is uploaded anywhere.
#[tokio::test(flavor = "current_thread")]
async fn a_daemon_without_servers_owes_nothing() {
    let _log = TestLog::new("no-servers");
    let tmp = tempfile::tempdir().unwrap();
    write_events(tmp.path(), "s-local", 2);
    let pool = pool_for(None);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    upstream.session_started("s-local");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !outbox_path(tmp.path(), "s-local", "hub").parent().unwrap().exists(),
        "no upstream state is written for a daemon with no server"
    );
    upstream.shutdown();
    pool.shutdown();
}
