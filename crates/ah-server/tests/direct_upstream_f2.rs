// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! G1 f2: one session's backlog does not hold back the sessions owed after it
//! (`ah_server::direct_upstream`).
//!
//! On 2026-12-03 a daemon uploading a large backlog to a slow hub (about 24 s
//! per request, about one in ten answered `5xx`) registered a session that
//! started meanwhile only after the whole backlog was sent: the upload worker
//! drained each session's backlog in one go and looked for new sessions only
//! between passes. Now an upload sends at most
//! `DirectUpstreamConfig::upload_batches_per_pass` appends per pass and gives
//! way after any append once another session became owed, and a pass that left
//! something owed on purpose starts the next one without waiting for the poll.
//!
//! The stand-in hub holds every append for `D` (a scaled hub request time).
//! Each test writes its tracing output to its own log file and prints the path
//! and size only on failure.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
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
            "ah-server-direct-upstream-f2-{name}-{}-{}.log",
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

/// Every session is running, with no terminal and nothing to serve.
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

/// What the stand-in hub saw: each registration and each answered append,
/// by session.
#[derive(Default)]
struct Seen {
    /// (session, when the registration arrived)
    registrations: Vec<(String, Instant)>,
    /// (session, the batch's last record, accepted)
    appends: Vec<(String, u64, bool)>,
}

impl Seen {
    fn registered_at(&self, session_id: &str) -> Option<Instant> {
        self.registrations.iter().find(|(id, _)| id == session_id).map(|(_, at)| *at)
    }

    /// The accepted appends of `session_id`.
    fn accepted(&self, session_id: &str) -> Vec<u64> {
        self.appends
            .iter()
            .filter(|(id, _, ok)| id == session_id && *ok)
            .map(|(_, last, _)| *last)
            .collect()
    }
}

/// A stand-in hub: registrations accepted at once; every append held for
/// `hold` (a scaled hub request), then acknowledged in full, except every
/// `fail_every`-th append overall, answered `500` (about one in ten on the
/// slow hub of 2026-12-03).
async fn start_slow_hub(
    hold: Duration,
    fail_every: Option<usize>,
    seen: Arc<Mutex<Seen>>,
) -> String {
    let appends_answered = Arc::new(AtomicUsize::new(0));
    let registrations = seen.clone();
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
                let seen = registrations.clone();
                async move {
                    seen.lock().unwrap().registrations.push((id, Instant::now()));
                    (
                        StatusCode::CREATED,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(
                move |UrlPath(id): UrlPath<String>, headers: axum::http::HeaderMap| {
                    let seen = seen.clone();
                    let answered = appends_answered.clone();
                    async move {
                        let last_seq = headers
                            .get("x-ah-last-event-seq")
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| value.parse::<u64>().ok())
                            .unwrap_or_default();
                        tokio::time::sleep(hold).await;
                        let nth = answered.fetch_add(1, Ordering::SeqCst) + 1;
                        let fail = fail_every.is_some_and(|every| nth.is_multiple_of(every));
                        seen.lock().unwrap().appends.push((id, last_seq, !fail));
                        if fail {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                            acknowledged_seq: last_seq,
                        })
                        .into_response()
                    }
                },
            ),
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
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    condition()
}

/// Wait until the pool holds the hub `Online`, so a bound measured from a
/// session's start does not include the pool's first connection (11 s on a
/// loaded host).
async fn hub_online(pool: &ServerConnectionPool) -> bool {
    wait_until(Duration::from_secs(30), || {
        pool.status().iter().any(|status| status.state == ConnectionState::Online)
    })
    .await
}

/// The scheduling slack a bound in request times allows on a loaded host.
const SLACK: Duration = Duration::from_millis(300);

/// G1 f2: a session that becomes owed while another session's backlog
/// uploads is registered within two hub request times (the append in flight
/// and its own registration), not after the whole backlog. The hub holds
/// every append for `D` and answers every tenth `500`.
#[tokio::test(flavor = "current_thread")]
async fn a_newly_owed_session_is_registered_between_the_batches_of_a_backlog() {
    let log = TestLog::new("owed-between-batches");
    let hold = Duration::from_millis(300);
    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let url = start_slow_hub(hold, Some(10), seen.clone()).await;
    let pool = pool_for(&url);
    let config = DirectUpstreamConfig {
        poll_interval: Duration::from_millis(500),
        max_backoff: Duration::from_millis(200),
        reverse_stream: false,
        ..DirectUpstreamConfig::default()
    };
    let batches = 40u32;
    let backlog = "a-backlog";
    let newcomer = "b-newcomer";
    write_events(tmp.path(), backlog, batches * config.batch_records as u32);
    write_events(tmp.path(), newcomer, 1);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        config,
    );
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    upstream.session_started(backlog);
    assert!(
        wait_until(Duration::from_secs(30), || {
            seen.lock().unwrap().accepted(backlog).len() >= 3
        })
        .await,
        "the backlog's upload begins"
    );

    let owed = Instant::now();
    upstream.session_started(newcomer);
    let registered = wait_until(Duration::from_secs(60), || {
        seen.lock().unwrap().registered_at(newcomer).is_some()
    })
    .await;
    // Read under the lock in a block of its own: the guard is gone before the
    // wait for the log line below.
    let (sent_before, registered_at) = {
        let seen = seen.lock().unwrap();
        (seen.accepted(backlog).len(), seen.registered_at(newcomer))
    };
    assert!(registered, "the newcomer is registered at all");
    let waited = registered_at.unwrap().saturating_duration_since(owed);
    let bound = hold * 2 + SLACK;
    assert!(
        waited <= bound,
        "the newcomer was registered {waited:?} after it became owed (bound {bound:?}, \
         2 hub requests of {hold:?}); the backlog had {sent_before} of {batches} appends \
         accepted by then: it waited for the backlog"
    );
    // Logged once the daemon reads the hub's answer, which can come after the
    // hub recorded the registration.
    let needles = ["upstream_session_owed_registered", newcomer, "latency_ms"];
    wait_until(Duration::from_secs(5), || {
        !log.lines_with(&needles).is_empty()
    })
    .await;
    assert_eq!(
        log.lines_with(&needles).len(),
        1,
        "the wait from owed to registered is logged once, at INFO"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// G1 f2: the per-pass cap does not starve a large backlog. A 50,000-record
/// backlog is sent in exactly ceil(50,000 / 256) appends, in time
/// proportional to them, though the poll interval is long (5 s) and a storm
/// of 30 new sessions (one per few batches) keeps making the upload give
/// way; and every one of those sessions is still registered within two hub
/// requests of becoming owed.
#[tokio::test(flavor = "current_thread")]
async fn a_capped_pass_does_not_starve_a_50k_backlog() {
    let _log = TestLog::new("no-starvation");
    let hold = Duration::from_millis(100);
    let poll = Duration::from_secs(5);
    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let url = start_slow_hub(hold, None, seen.clone()).await;
    let pool = pool_for(&url);
    let config = DirectUpstreamConfig {
        poll_interval: poll,
        max_backoff: Duration::from_millis(200),
        reverse_stream: false,
        ..DirectUpstreamConfig::default()
    };
    let batch = config.batch_records as u64;
    let records = 50_000u32;
    let backlog = "a-backlog";
    write_events(tmp.path(), backlog, records);
    let storm: Vec<String> = (0..30).map(|i| format!("s-storm-{i:02}")).collect();
    for session_id in &storm {
        write_events(tmp.path(), session_id, 1);
    }
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        config,
    );
    assert!(hub_online(&pool).await, "the pool connects to the hub");

    let started = Instant::now();
    upstream.session_started(backlog);
    let expected_appends = u64::from(records).div_ceil(batch) as usize;
    // Pace the storm with the backlog: one new session every 6 accepted appends.
    let mut owed_at = Vec::new();
    for (i, session_id) in storm.iter().enumerate() {
        let after = (i + 1) * 6;
        let reached = wait_until(Duration::from_secs(120), || {
            seen.lock().unwrap().accepted(backlog).len() >= after
        })
        .await;
        assert!(
            reached,
            "the backlog reaches {after} appends (storm session {i})"
        );
        owed_at.push((session_id.clone(), Instant::now()));
        upstream.session_started(session_id);
    }
    let budget = hold + Duration::from_millis(100);
    let bound = budget * (expected_appends + storm.len()) as u32 + poll * 2;
    let done = wait_until(bound + Duration::from_secs(60), || {
        seen.lock().unwrap().accepted(backlog).last().copied() == Some(u64::from(records))
    })
    .await;
    let elapsed = started.elapsed();
    let seen = seen.lock().unwrap();
    let accepted = seen.accepted(backlog);
    assert!(
        done,
        "the backlog is sent in full ({} of {expected_appends} appends)",
        accepted.len()
    );
    assert_eq!(
        accepted.len(),
        expected_appends,
        "the backlog took exactly ceil({records} / {batch}) appends (none resent)"
    );
    assert!(
        elapsed <= bound,
        "the {records}-record backlog took {elapsed:?}, over its bound {bound:?} \
         ({expected_appends} appends and {} storm uploads at {budget:?}, plus 2 polls of \
         {poll:?}): a capped pass waited for the poll",
        storm.len()
    );
    let late: Vec<String> = owed_at
        .iter()
        .filter_map(|(session_id, owed)| {
            let waited =
                seen.registered_at(session_id).map(|at| at.saturating_duration_since(*owed));
            match waited {
                Some(waited) if waited <= hold * 2 + SLACK => None,
                other => Some(format!("{session_id}: {other:?}")),
            }
        })
        .collect();
    assert!(
        late.is_empty(),
        "storm sessions registered later than 2 hub requests ({:?}) after becoming owed, or \
         never: {late:?}",
        hold * 2 + SLACK
    );
    drop(seen);
    upstream.shutdown();
    pool.shutdown();
}
