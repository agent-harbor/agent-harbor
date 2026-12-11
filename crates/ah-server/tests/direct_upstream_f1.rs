// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! G1 f1: the sessions a daemon's start-up reconciliation left running are
//! owed to its servers at once (`DirectUpstream::sessions_owed_at_start`),
//! not only once each recorder registers again, which an idle session does
//! with its next event. Against a loopback stand-in hub that holds every
//! append for `D` (a scaled hub request time) and records registrations,
//! their statuses and finalizes.
//!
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
            "ah-server-direct-upstream-f1-{name}-{}-{}.log",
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

/// Every session reports `status`, which a test changes as a later
/// reconciliation would change the session's row.
struct StatusSessions(Arc<Mutex<SessionStatus>>);

#[async_trait::async_trait]
impl LocalSessions for StatusSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        let status = self.0.lock().unwrap().clone();
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(status)
        })
    }
    async fn diff(&self, session_id: &str) -> DaemonDiffAnswer {
        RunningSessions.diff(session_id).await
    }
    async fn logs(
        &self,
        session_id: &str,
        query: &ah_rest_api_contract::LogQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.logs(session_id, query).await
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
    /// (session, the status the registration carried)
    statuses: Vec<(String, String)>,
    /// The sessions whose recording was finalized.
    finalized: Vec<String>,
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
    let finalizes = seen.clone();
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(
                move |UrlPath(id): UrlPath<String>,
                      axum::Json(body): axum::Json<serde_json::Value>| {
                    let seen = registrations.clone();
                    async move {
                        let status = body["status"].as_str().unwrap_or_default().to_string();
                        let mut seen = seen.lock().unwrap();
                        seen.statuses.push((id.clone(), status));
                        seen.registrations.push((id, Instant::now()));
                        drop(seen);
                        (
                            StatusCode::CREATED,
                            axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                        )
                    }
                },
            ),
        )
        .route(
            "/api/v1/sessions/:id/recording/finalize",
            post(move |UrlPath(id): UrlPath<String>| {
                let seen = finalizes.clone();
                async move {
                    seen.lock().unwrap().finalized.push(id);
                    axum::Json(ah_rest_api_contract::RecordingFinalizeResponse {
                        finalized_at: "2026-12-05T10:00:00Z".to_string(),
                    })
                    .into_response()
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

fn config(poll: Duration) -> DirectUpstreamConfig {
    DirectUpstreamConfig {
        poll_interval: poll,
        max_backoff: Duration::from_millis(200),
        reverse_stream: false,
        adoption_window: Duration::ZERO,
        ..DirectUpstreamConfig::default()
    }
}

/// G1 f1: a session the start left running, with no recorder connected and
/// no event after the start, is registered on the hub within two hub requests
/// of the start owing it, and the owed->registered wait is logged.
#[tokio::test(flavor = "current_thread")]
async fn a_session_left_running_at_start_is_registered_without_its_recorder() {
    let log = TestLog::new("owed-at-start");
    let hold = Duration::from_millis(300);
    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let url = start_slow_hub(hold, None, seen.clone()).await;
    let pool = pool_for(&url);
    let session_id = "idle-since-the-start";
    write_events(tmp.path(), session_id, 3);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        config(Duration::from_secs(5)),
    );
    assert!(hub_online(&pool).await, "the pool connects to the hub");

    let owed = Instant::now();
    upstream.sessions_owed_at_start(&[session_id.to_string()]);
    let registered = wait_until(Duration::from_secs(20), || {
        seen.lock().unwrap().registered_at(session_id).is_some()
    })
    .await;
    let registered_at = seen.lock().unwrap().registered_at(session_id);
    assert!(
        registered,
        "a session left running at the start was not registered without its recorder"
    );
    let waited = registered_at.unwrap().saturating_duration_since(owed);
    let bound = hold * 2 + SLACK;
    assert!(
        waited <= bound,
        "the session left running at the start was registered {waited:?} after the start \
         owed it (bound {bound:?})"
    );
    let needles = ["upstream_session_owed_registered", session_id, "latency_ms"];
    wait_until(Duration::from_secs(5), || {
        !log.lines_with(&needles).is_empty()
    })
    .await;
    assert_eq!(
        log.lines_with(&needles).len(),
        1,
        "the owed->registered wait is logged once"
    );
    assert_eq!(
        log.lines_with(&["upstream_session_owed", session_id, "reason=\"start\""]).len(),
        1,
        "the start's owing is logged with its reason"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// G1 f1: a session the start left running whose recorder never returns
/// stays registered as running until the next start's reconciliation
/// interrupts its row; that status then reaches the hub as a new
/// registration, and the recording is finalized (adoption window 0 here).
/// Nothing times such a session out between starts (a G7 follow-up).
#[tokio::test(flavor = "current_thread")]
async fn a_left_running_session_whose_recorder_never_returns_is_settled_by_the_next_reconciliation()
{
    let _log = TestLog::new("never-returns");
    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let url = start_slow_hub(Duration::from_millis(20), None, seen.clone()).await;
    let pool = pool_for(&url);
    let session_id = "recorder-gone";
    write_events(tmp.path(), session_id, 2);
    let status = Arc::new(Mutex::new(SessionStatus::Running));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(StatusSessions(status.clone())),
        config(Duration::from_millis(100)),
    );
    assert!(hub_online(&pool).await, "the pool connects to the hub");

    upstream.sessions_owed_at_start(&[session_id.to_string()]);
    let statuses = |seen: &Seen| -> Vec<String> {
        seen.statuses
            .iter()
            .filter(|(id, _)| id == session_id)
            .map(|(_, status)| status.clone())
            .collect()
    };
    assert!(
        wait_until(Duration::from_secs(10), || {
            statuses(&seen.lock().unwrap()) == vec!["running".to_string()]
        })
        .await,
        "registered as running first: {:?}",
        statuses(&seen.lock().unwrap())
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        seen.lock().unwrap().finalized.is_empty(),
        "a running session's recording was finalized"
    );

    // The next start's reconciliation interrupts its row.
    *status.lock().unwrap() = SessionStatus::Interrupted;
    assert!(
        wait_until(Duration::from_secs(10), || {
            let seen = seen.lock().unwrap();
            statuses(&seen).last().map(String::as_str) == Some("interrupted")
                && seen.finalized.iter().any(|id| id == session_id)
        })
        .await,
        "the interruption did not reach the hub and finalize the recording: statuses {:?}, \
         finalized {:?}",
        statuses(&seen.lock().unwrap()),
        seen.lock().unwrap().finalized
    );
    upstream.shutdown();
    pool.shutdown();
}

/// How long the burst test's 50 sessions may take, all registered, after the
/// start owes them: each costs at most two hub requests (its registration and
/// its one-record append), at D (100 ms) plus 100 ms of overhead each, and
/// the worker may wait out two polls (5 s each):
/// 50 x 2 x (100 ms + 100 ms) + 2 x 5 s = 30 s.
const BURST_ALL_REGISTERED_BOUND: Duration = Duration::from_secs(30);

/// How long the burst test's backlog may take to finish, after the start owes
/// its 50 sessions: every one of its 60 appends and the 50 sessions' appends
/// at D (100 ms) plus 100 ms each, and two polls (5 s each):
/// (60 + 50) x (100 ms + 100 ms) + 2 x 5 s = 32 s. f2's per-pass cap lets the
/// 50 sessions go first; a backlog that then waited for the poll on every
/// pass (starved) would take minutes.
const BACKLOG_AFTER_BURST_BOUND: Duration = Duration::from_secs(32);

/// G1 f1: a start that leaves ~50 sessions running owes them all at once:
/// every one is registered, the first within two hub requests, while a large
/// backlog keeps uploading (f2's per-pass cap applies, no starvation).
#[tokio::test(flavor = "current_thread")]
async fn a_start_owing_fifty_sessions_registers_all_without_starving_a_backlog() {
    let log = TestLog::new("burst-at-start");
    let hold = Duration::from_millis(100);
    let poll = Duration::from_secs(5);
    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let url = start_slow_hub(hold, None, seen.clone()).await;
    let pool = pool_for(&url);
    let backlog = "a-backlog";
    let batches = 60u32;
    let cfg = config(poll);
    let batch = cfg.batch_records as u32;
    write_events(tmp.path(), backlog, batches * batch);
    let left: Vec<String> = (0..50).map(|i| format!("s-left-{i:02}")).collect();
    for session_id in &left {
        write_events(tmp.path(), session_id, 1);
    }
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        cfg,
    );
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    upstream.session_started(backlog);
    assert!(
        wait_until(Duration::from_secs(30), || seen
            .lock()
            .unwrap()
            .accepted(backlog)
            .len()
            >= 3)
        .await,
        "the backlog's upload begins"
    );

    let owed = Instant::now();
    let owed_before = upstream.sessions_owed();
    upstream.sessions_owed_at_start(&left);
    assert_eq!(
        upstream.sessions_owed() - owed_before,
        left.len() as u64,
        "the start's 50 sessions count as 50 owed sessions, not one call"
    );
    let all_bound = BURST_ALL_REGISTERED_BOUND;
    let all = wait_until(all_bound + Duration::from_secs(30), || {
        let seen = seen.lock().unwrap();
        left.iter().all(|id| seen.registered_at(id).is_some())
    })
    .await;
    // Read under the lock in a block of its own: the guard is gone before the
    // waits below.
    let (first, last) = {
        let seen_now = seen.lock().unwrap();
        let missing: Vec<&String> =
            left.iter().filter(|id| seen_now.registered_at(id).is_none()).collect();
        assert!(
            all,
            "sessions owed at the start were never registered: {missing:?}"
        );
        let first = left
            .iter()
            .filter_map(|id| seen_now.registered_at(id))
            .min()
            .unwrap()
            .saturating_duration_since(owed);
        let last = left
            .iter()
            .filter_map(|id| seen_now.registered_at(id))
            .max()
            .unwrap()
            .saturating_duration_since(owed);
        (first, last)
    };
    assert!(
        first <= hold * 2 + SLACK,
        "the first of the start's sessions was registered {first:?} after the start owed \
         them (bound {:?})",
        hold * 2 + SLACK
    );
    assert!(
        last <= all_bound,
        "the last of the start's 50 sessions was registered {last:?} after the start owed \
         them (BURST_ALL_REGISTERED_BOUND {all_bound:?})"
    );
    // Long enough for a starved backlog to finish too, so its time is measured.
    let finished = wait_until(BACKLOG_AFTER_BURST_BOUND + Duration::from_secs(240), || {
        seen.lock().unwrap().accepted(backlog).last().copied() == Some(u64::from(batches * batch))
    })
    .await;
    let took = owed.elapsed();
    let _ = writeln!(
        std::io::stderr().lock(),
        "BURST-TIMING first={first:?} last={last:?} (BURST_ALL_REGISTERED_BOUND \
         {BURST_ALL_REGISTERED_BOUND:?}) backlog_end={took:?} (BACKLOG_AFTER_BURST_BOUND \
         {BACKLOG_AFTER_BURST_BOUND:?})"
    );
    assert!(
        finished,
        "the backlog was not sent in full after the start's sessions"
    );
    assert!(
        took <= BACKLOG_AFTER_BURST_BOUND,
        "the backlog finished {took:?} after the start owed its 50 sessions, over \
         BACKLOG_AFTER_BURST_BOUND {BACKLOG_AFTER_BURST_BOUND:?}: starved behind them"
    );
    assert_eq!(
        log.lines_with(&["upstream_session_owed", "reason=\"start\""]).len(),
        left.len(),
        "each session owed at the start is logged once"
    );
    upstream.shutdown();
    pool.shutdown();
}
