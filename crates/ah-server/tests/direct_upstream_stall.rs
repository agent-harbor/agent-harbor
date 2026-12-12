// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An upload worker that waits on one session's local step does not stop
//! registering the others (`ah_server::direct_upstream`).
//!
//! On 2026-12-08 bare-002's daemon registered 2 of 52 owed sessions after
//! its 11:10Z start and none after its 11:45Z start, and logged nothing more
//! about any of them: no request failed (the first failure of a streak is a
//! WARN), the worker did not die (a release build aborts on a panic), and
//! the hub stayed online. The worker sat in an await that never ended. Its
//! hub requests are bounded by the request timeout, but its local steps
//! were not: the description of a session (`LocalSessions::describe`, the
//! REST session view and two database transactions on a daemon), the
//! adoption of a name, the deletion of a session. And the bulk registration
//! described every live session before it sent anything, so one description
//! that never ended held every registration back, without a word.
//!
//! The stand-in daemon's description of one session never ends; the
//! stand-in hub answers everything at once, the bulk route included. Every
//! other session, and one started later, must be registered within a few
//! request timeouts, and a WARN must name the session and the step that
//! stalled. Mocks: the hub is an in-process axum stand-in and the daemon's
//! sessions a `LocalSessions` stub, because the defect is the worker's own
//! scheduling, which neither a real hub nor a real daemon store can be made
//! to stall on demand; the recordings, the pool and the HTTP transport are
//! real.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionRegistration, SessionEvent, SessionStatus,
};
use ah_server::direct_upstream::{DirectUpstream, DirectUpstreamConfig, LocalSessions};
use ah_server::server_pool::{
    CatalogOnlyResolver, ConnectionState, ServerConnectionPool, ServerPoolConfig,
};
use axum::Router;
use axum::extract::Path as UrlPath;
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
            "ah-server-direct-upstream-stall-{name}-{}-{}.log",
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

    /// The logged lines that contain every one of `needles`.
    fn lines_with(&self, needles: &[&str]) -> Vec<String> {
        std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter(|line| needles.iter().all(|needle| line.contains(needle)))
            .map(str::to_string)
            .collect()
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

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

/// Every session runs; the description of `stuck` never ends.
struct OneDescriptionNeverEnds {
    stuck: &'static str,
}

#[async_trait::async_trait]
impl LocalSessions for OneDescriptionNeverEnds {
    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration> {
        if session_id == self.stuck {
            std::future::pending::<()>().await;
        }
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        })
    }
    async fn diff(&self, _session_id: &str) -> DaemonDiffAnswer {
        not_found()
    }
    async fn logs(
        &self,
        _session_id: &str,
        _query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        not_found()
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

/// A stand-in hub that accepts every registration, one at a time or in bulk,
/// and every append, at once, noting when each session was registered first.
async fn start_hub(registered: Arc<Mutex<BTreeMap<String, Instant>>>) -> String {
    let single = registered.clone();
    let bulk = registered;
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(move |UrlPath(id): UrlPath<String>| {
                let registered = single.clone();
                async move {
                    registered.lock().unwrap().entry(id).or_insert_with(Instant::now);
                    (
                        StatusCode::CREATED,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/direct-sessions",
            put(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let registered = bulk.clone();
                async move {
                    let ids: Vec<String> = body["sessions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|entry| entry["id"].as_str().map(str::to_string))
                        .collect();
                    let now = Instant::now();
                    let mut seen = registered.lock().unwrap();
                    for id in &ids {
                        seen.entry(id.clone()).or_insert(now);
                    }
                    axum::Json(serde_json::json!({
                        "sessions": ids
                            .iter()
                            .map(|id| serde_json::json!({"id": id, "outcome": "registered"}))
                            .collect::<Vec<_>>()
                    }))
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(move |headers: axum::http::HeaderMap| async move {
                let last_seq = headers
                    .get("x-ah-last-event-seq")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or_default();
                axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                    acknowledged_seq: last_seq,
                })
                .into_response()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

/// A reverse stream or a pool stream that never sends anything.
async fn idle_sse() -> impl IntoResponse {
    let stream = futures_util::stream::pending::<Result<Event, Infallible>>();
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
}

fn pool_for(url: &str) -> ServerConnectionPool {
    let config = ServerPoolConfig {
        probe_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    };
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let catalog: BTreeMap<String, ServerEntry> = [(
        "hub".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: url.to_string(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        },
    )]
    .into_iter()
    .collect();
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

async fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    condition()
}

/// 50 live sessions are owed at the daemon's start; the description of the
/// eighth (in the worker's order) never ends. The 49 others are registered
/// within a few request timeouts, and so is a session started afterwards; a
/// WARN names the stalled session and its step.
#[tokio::test(flavor = "current_thread")]
async fn a_description_that_never_ends_holds_back_no_other_registration() {
    let log = TestLog::new("stalled-description");
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(BTreeMap::<String, Instant>::new()));
    let url = start_hub(registered.clone()).await;
    let pool = pool_for(&url);
    let request_timeout = Duration::from_millis(500);
    let config = DirectUpstreamConfig {
        poll_interval: Duration::from_millis(200),
        max_backoff: Duration::from_secs(2),
        request_timeout,
        reverse_stream: false,
        ..DirectUpstreamConfig::default()
    };
    let sessions: Vec<String> = (0..50).map(|i| format!("s-{i:02}")).collect();
    let stuck = "s-07";
    for session_id in &sessions {
        write_events(tmp.path(), session_id, 3);
    }
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(OneDescriptionNeverEnds { stuck }),
        config,
    );
    assert!(
        wait_until(Duration::from_secs(30), || {
            pool.status().iter().any(|status| status.state == ConnectionState::Online)
        })
        .await,
        "the pool connects to the hub"
    );
    let owed = Instant::now();
    for session_id in &sessions {
        upstream.session_started(session_id);
    }
    // A few request timeouts: the stalled description's own, and the passes
    // around it. Before the fix nothing was registered at all.
    let bound = request_timeout * 8;
    let others: Vec<&String> = sessions.iter().filter(|id| id.as_str() != stuck).collect();
    let all_others = wait_until(bound, || {
        let seen = registered.lock().unwrap();
        others.iter().all(|id| seen.contains_key(id.as_str()))
    })
    .await;
    let missing: Vec<String> = {
        let seen = registered.lock().unwrap();
        others
            .iter()
            .filter(|id| !seen.contains_key(id.as_str()))
            .map(|id| id.to_string())
            .collect()
    };
    assert!(
        all_others,
        "every session but the stalled one is registered within {bound:?} of becoming owed \
         (waited {:?}); {} were not: {missing:?}",
        owed.elapsed(),
        missing.len()
    );

    // A session started after the stall is registered as promptly.
    write_events(tmp.path(), "t-newcomer", 1);
    let started = Instant::now();
    upstream.session_started("t-newcomer");
    assert!(
        wait_until(bound, || registered
            .lock()
            .unwrap()
            .contains_key("t-newcomer"))
        .await,
        "a session started after the stall is registered within {bound:?} (waited {:?})",
        started.elapsed()
    );

    let warned = wait_until(Duration::from_secs(5), || {
        !log.lines_with(&["WARN", "upstream_local_step_stalled", stuck, "describe"])
            .is_empty()
    })
    .await;
    assert!(warned, "a WARN names the stalled session and its step");
    assert!(
        !registered.lock().unwrap().contains_key(stuck),
        "anti-vacuity: the stalled session itself was not registered (its description never ended)"
    );
    upstream.shutdown();
    pool.shutdown();
}
