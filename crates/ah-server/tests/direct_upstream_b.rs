// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! (b): the daemon's upstream retries and refusals (`ah_server::direct_upstream`).
//!
//! - B1: a request of one session that times out defers that session alone;
//!   the pass goes on with the others.
//! - B2: a bulk registration chunk that times out is halved, never sent whole
//!   again on that connection.
//! - B3: a refusal is permanent only when retrying cannot change it (a
//!   registration's `409`, or a `400` naming one of the server's own
//!   registration rules); `408`/`425`/`429`/`413` are retried, never given
//!   up; any other client error is retried a bounded number of times.
//! - B4: a finalize the server refuses for holding another number of records
//!   resumes the upload from the server's number; an upload given up on it
//!   before is taken up again once at a daemon start.
//!
//! The stand-in hub answers each request as the test scripts it and records
//! what it was sent. Each test writes its tracing output to its own log file
//! and prints the path and size only on failure.

use std::collections::{BTreeMap, HashMap, VecDeque};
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
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, OutboxState, outbox_path, read_outbox,
};
use ah_server::server_pool::{
    CatalogOnlyResolver, ConnectionState, ServerConnectionPool, ServerPoolConfig,
};
use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-direct-upstream-b-{name}-{}-{}.log",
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

/// Each session's status as this machine reports it (running unless named).
#[derive(Default)]
struct Sessions {
    ended: Vec<String>,
}

fn not_found() -> DaemonDiffAnswer {
    DaemonDiffAnswer {
        status: 404,
        body: serde_json::Value::Null,
    }
}

#[async_trait::async_trait]
impl LocalSessions for Sessions {
    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration> {
        let status = if self.ended.iter().any(|ended| ended == session_id) {
            SessionStatus::Completed
        } else {
            SessionStatus::Running
        };
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(status)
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

/// How the stand-in hub answers one request.
#[derive(Clone, Debug)]
enum Answer {
    /// Wait this long, then answer as the route does by default.
    Slow(Duration),
    /// This status with this JSON body.
    Status(u16, serde_json::Value),
}

/// What the stand-in hub was sent, and what it answers next.
#[derive(Default)]
struct Hub {
    /// Per session, the scripted answers to its registrations, in order;
    /// once used up, a registration is accepted at once.
    registrations: HashMap<String, VecDeque<Answer>>,
    /// Per session, the scripted answers to its finalizes, in order.
    finalizes: HashMap<String, VecDeque<Answer>>,
    /// Whether the bulk route exists, and how long it holds a chunk of more
    /// than `bulk_fast_up_to` sessions.
    bulk: Option<(Duration, usize)>,
    /// (session, when) of each registration that arrived.
    registered: Vec<(String, Instant)>,
    /// The size of each bulk chunk that arrived.
    chunks: Vec<usize>,
    /// (session, the batch's last record) of each accepted append.
    appends: Vec<(String, u64)>,
    /// (session, the final number) of each finalize that arrived.
    finalized: Vec<(String, u64)>,
    /// The highest record each session's appends reached.
    held: HashMap<String, u64>,
}

type Shared = Arc<Mutex<Hub>>;

fn json(status: u16, body: serde_json::Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn register(State(hub): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let next = {
        let mut hub = hub.lock().unwrap();
        hub.registered.push((id.clone(), Instant::now()));
        hub.registrations.get_mut(&id).and_then(VecDeque::pop_front)
    };
    match next {
        Some(Answer::Slow(wait)) => tokio::time::sleep(wait).await,
        Some(Answer::Status(status, body)) => return json(status, body),
        None => {}
    }
    json(
        201,
        serde_json::json!({"sessionId": id, "origin": "device-a"}),
    )
}

async fn register_bulk(State(hub): State<Shared>, body: axum::Json<serde_json::Value>) -> Response {
    let ids: Vec<String> = body["sessions"]
        .as_array()
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| session["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let hold = {
        let mut hub = hub.lock().unwrap();
        let Some((hold, fast_up_to)) = hub.bulk else {
            return json(404, serde_json::json!({}));
        };
        hub.chunks.push(ids.len());
        for id in &ids {
            hub.registered.push((id.clone(), Instant::now()));
        }
        (ids.len() > fast_up_to).then_some(hold)
    };
    if let Some(hold) = hold {
        tokio::time::sleep(hold).await;
    }
    let sessions: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({"id": id, "outcome": "registered"}))
        .collect();
    json(200, serde_json::json!({ "sessions": sessions }))
}

async fn append(
    State(hub): State<Shared>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    let last = headers
        .get("x-ah-last-event-seq")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_default();
    let mut hub = hub.lock().unwrap();
    hub.appends.push((id.clone(), last));
    let held = hub.held.entry(id).or_default();
    *held = (*held).max(last);
    json(200, serde_json::json!({ "acknowledged_seq": last }))
}

async fn finalize(
    State(hub): State<Shared>,
    UrlPath(id): UrlPath<String>,
    body: axum::Json<serde_json::Value>,
) -> Response {
    let final_seq = body["final_event_seq"].as_u64().unwrap_or_default();
    let next = {
        let mut hub = hub.lock().unwrap();
        hub.finalized.push((id.clone(), final_seq));
        hub.finalizes.get_mut(&id).and_then(VecDeque::pop_front)
    };
    match next {
        Some(Answer::Slow(wait)) => tokio::time::sleep(wait).await,
        Some(Answer::Status(status, body)) => return json(status, body),
        None => {}
    }
    json(
        200,
        serde_json::json!({"finalized_at": "2026-12-06T00:00:00Z"}),
    )
}

/// A reverse stream or a pool stream that never sends anything.
async fn idle_sse() -> impl IntoResponse {
    let stream = futures_util::stream::pending::<Result<Event, Infallible>>();
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
}

async fn start_hub(hub: Shared) -> String {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route("/api/v1/direct-sessions", put(register_bulk))
        .route("/api/v1/sessions/:id/direct", put(register))
        .route("/api/v1/sessions/:id/recording/append", post(append))
        .route("/api/v1/sessions/:id/recording/finalize", post(finalize))
        .with_state(hub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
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

/// Write `session_id`'s outbox for the hub as a daemon left it.
fn write_outbox(recordings: &Path, session_id: &str, state: &OutboxState) {
    let path = outbox_path(recordings, session_id, "hub");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(state).unwrap()).unwrap();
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

async fn hub_online(pool: &ServerConnectionPool) -> bool {
    wait_until(Duration::from_secs(30), || {
        pool.status().iter().any(|status| status.state == ConnectionState::Online)
    })
    .await
}

/// A daemon with short timeouts and backoffs, scaled for tests.
fn config() -> DirectUpstreamConfig {
    DirectUpstreamConfig {
        poll_interval: Duration::from_millis(100),
        request_timeout: Duration::from_millis(300),
        max_backoff: Duration::from_secs(2),
        reverse_stream: false,
        ..DirectUpstreamConfig::default()
    }
}

fn start(
    tmp: &Path,
    pool: &ServerConnectionPool,
    sessions: Sessions,
    config: DirectUpstreamConfig,
) -> DirectUpstream {
    DirectUpstream::start(
        pool.clone(),
        tmp.to_path_buf(),
        "device-a".to_string(),
        Arc::new(sessions),
        config,
    )
}

/// The `409` a hub answers a finalize whose number differs from the records
/// it holds.
fn count_mismatch(held: u64, sent: u64) -> Answer {
    Answer::Status(
        409,
        serde_json::json!({
            "error": "final_event_seq does not match server acknowledged_seq",
            "acknowledged_seq": held,
            "received_final_event_seq": sent,
        }),
    )
}

/// T1 (B1): a session whose registration keeps timing out is deferred on its
/// own; another session's backlog, which needs several passes, uploads
/// meanwhile at the pace of a server that answers it at once, not at the
/// pace of a pass that stops at every timeout and backs off.
#[tokio::test(flavor = "current_thread")]
async fn a_session_that_times_out_holds_no_other_back() {
    let _log = TestLog::new("timeout-per-session");
    let tmp = tempfile::tempdir().unwrap();
    let hub: Shared = Arc::default();
    let slow = "a-slow";
    let backlog = "b-backlog";
    hub.lock().unwrap().registrations.insert(
        slow.to_string(),
        (0..100).map(|_| Answer::Slow(Duration::from_secs(5))).collect(),
    );
    let url = start_hub(hub.clone()).await;
    let pool = pool_for(&url);
    let config = config();
    // Four passes' worth of appends (G1 f2's per-pass cap).
    let records = (4 * config.upload_batches_per_pass * config.batch_records) as u32;
    write_events(tmp.path(), slow, 1);
    write_events(tmp.path(), backlog, records);
    let upstream = start(tmp.path(), &pool, Sessions::default(), config);
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    let began = Instant::now();
    upstream.session_started(slow);
    upstream.session_started(backlog);
    // Bounds (2026-12-06 gate on gpu-server-001 at load ~95): the backlog
    // took about 1.4 s with the slow session deferred on its own; with every
    // timeout stopping the pass it was not uploaded in 30 s.
    let done = wait_until(Duration::from_secs(15), || {
        hub.lock().unwrap().held.get(backlog).copied() == Some(u64::from(records))
    })
    .await;
    let took = began.elapsed();
    let slow_attempts = hub.lock().unwrap().registered.iter().filter(|(id, _)| id == slow).count();
    // Each registration of the slow session is held past the daemon's
    // request timeout: one sent is one timed out.
    assert!(
        slow_attempts >= 1,
        "the slow session's registration was never sent: no timeout was exercised"
    );
    assert!(
        done && took < Duration::from_secs(8),
        "the backlog took {took:?} (all uploaded: {done}) while the slow session timed out \
         {slow_attempts} times: a timeout held the other session back"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// T2 (B2): a bulk registration of 8 sessions that times out is sent again
/// in chunks of 4 (then smaller), never as 8 again on that connection.
#[tokio::test(flavor = "current_thread")]
async fn a_bulk_chunk_that_times_out_is_halved() {
    let _log = TestLog::new("bulk-halved");
    let tmp = tempfile::tempdir().unwrap();
    let hub: Shared = Arc::default();
    // Chunks of more than 4 sessions take 5 s (past the 300 ms timeout).
    hub.lock().unwrap().bulk = Some((Duration::from_secs(5), 4));
    let url = start_hub(hub.clone()).await;
    let pool = pool_for(&url);
    let ids: Vec<String> = (0..8).map(|i| format!("s-{i}")).collect();
    for id in &ids {
        write_events(tmp.path(), id, 1);
        // A slow hub is slow for these sessions' own registrations too: a
        // timed-out chunk falling back to them registers nothing, and only
        // a smaller chunk does.
        hub.lock().unwrap().registrations.insert(
            id.clone(),
            (0..20).map(|_| Answer::Slow(Duration::from_secs(5))).collect(),
        );
    }
    let upstream = start(tmp.path(), &pool, Sessions::default(), config());
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    // Started together, so one pass finds all eight to register.
    for id in &ids {
        upstream.session_started(id);
    }
    // Each session sent in bulk twice: in the first chunk, then in a
    // smaller one (or, if a timed-out chunk were sent whole again, in it).
    assert!(
        wait_until(Duration::from_secs(30), || {
            hub.lock().unwrap().chunks.iter().sum::<usize>() >= 2 * ids.len()
        })
        .await,
        "the sessions were not sent in bulk again after the timeout: {:?}",
        hub.lock().unwrap().chunks
    );
    let chunks = hub.lock().unwrap().chunks.clone();
    assert_eq!(
        chunks.first(),
        Some(&8),
        "the first chunk carries all eight: {chunks:?}"
    );
    assert_eq!(
        chunks.iter().filter(|size| **size == 8).count(),
        1,
        "the chunk of 8 was sent again after it timed out: {chunks:?}"
    );
    assert!(
        chunks[1..].iter().all(|size| *size <= 4),
        "then chunks of at most 4: {chunks:?}"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// T3 (B3): a `429` to a registration is retried after the wait the server
/// asked for, and the session is registered; its upload is not given up.
#[tokio::test(flavor = "current_thread")]
async fn a_busy_servers_refusal_is_retried_not_given_up() {
    let _log = TestLog::new("busy-429");
    let tmp = tempfile::tempdir().unwrap();
    let hub: Shared = Arc::default();
    let id = "s-busy";
    hub.lock().unwrap().registrations.insert(
        id.to_string(),
        VecDeque::from([Answer::Status(
            429,
            serde_json::json!({"code": "busy", "retryAfterSeconds": 1}),
        )]),
    );
    let url = start_hub(hub.clone()).await;
    let pool = pool_for(&url);
    write_events(tmp.path(), id, 3);
    let upstream = start(tmp.path(), &pool, Sessions::default(), config());
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    upstream.session_started(id);
    let registered = wait_until(Duration::from_secs(15), || {
        hub.lock().unwrap().held.get(id).copied() == Some(3)
    })
    .await;
    let outbox = read_outbox(tmp.path(), id, "hub").unwrap_or_default();
    assert_eq!(
        outbox.abandoned, None,
        "the session was given up on a 429: {:?}",
        outbox.abandoned
    );
    assert!(
        registered,
        "the session is registered and uploaded after the 429"
    );
    let times: Vec<Instant> = hub
        .lock()
        .unwrap()
        .registered
        .iter()
        .filter(|(r, _)| r == id)
        .map(|(_, at)| *at)
        .collect();
    assert!(
        times.len() >= 2 && times[1] - times[0] >= Duration::from_millis(900),
        "the retry waited the second the server asked for: {:?}",
        times.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>()
    );
    upstream.shutdown();
    pool.shutdown();
}

/// T4 (B3): a registration refused `400` by one of the server's own rules is
/// given up at once, said at ERROR; one refused `400` by anything else (an
/// extractor's rejection) is retried, and given up only after the bounded
/// number of refusals.
#[tokio::test(flavor = "current_thread")]
async fn a_rule_refusal_is_final_and_an_unknown_400_is_bounded() {
    let log = TestLog::new("refusal-classes");
    let tmp = tempfile::tempdir().unwrap();
    let hub: Shared = Arc::default();
    let rule = "s-rule";
    let unknown = "s-unknown";
    let problem = |detail: &str| {
        Answer::Status(
            400,
            serde_json::json!({
                "type": "https://docs.example.com/errors/bad-request",
                "title": "Bad Request",
                "status": 400,
                "detail": detail,
            }),
        )
    };
    {
        let mut hub = hub.lock().unwrap();
        hub.registrations.insert(
            rule.to_string(),
            (0..10)
                .map(|_| problem("host must be 1-64 ASCII letters, digits, '-', '_' or '.'"))
                .collect(),
        );
        hub.registrations.insert(
            unknown.to_string(),
            (0..10)
                .map(|_| problem("Failed to deserialize the JSON body into the target type"))
                .collect(),
        );
    }
    let url = start_hub(hub.clone()).await;
    let pool = pool_for(&url);
    write_events(tmp.path(), rule, 1);
    write_events(tmp.path(), unknown, 1);
    let upstream = start(tmp.path(), &pool, Sessions::default(), config());
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    upstream.session_started(rule);
    upstream.session_started(unknown);
    let given_up = |id: &str| {
        read_outbox(tmp.path(), id, "hub").is_some_and(|outbox| outbox.abandoned.is_some())
    };
    assert!(
        wait_until(Duration::from_secs(20), || given_up(rule)
            && given_up(unknown))
        .await,
        "both sessions' uploads are given up"
    );
    let attempts =
        |id: &str| hub.lock().unwrap().registered.iter().filter(|(r, _)| r == id).count();
    assert_eq!(attempts(rule), 1, "a rule refusal is not retried");
    assert_eq!(
        attempts(unknown),
        3,
        "an unknown 400 was given up after {} refusals, not the bounded 3",
        attempts(unknown)
    );
    assert_eq!(
        log.lines_with(&["ERROR", "upstream_registration_rule_mismatch", rule]).len(),
        1,
        "the rule refusal is said once at ERROR"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// T5 (B4): a finalize the server refuses for holding fewer records than it
/// names resumes the upload from the server's number and finalizes.
#[tokio::test(flavor = "current_thread")]
async fn a_finalize_the_server_counts_short_resumes_from_its_number() {
    let _log = TestLog::new("finalize-resync");
    let tmp = tempfile::tempdir().unwrap();
    let hub: Shared = Arc::default();
    let id = "s-ended";
    hub.lock()
        .unwrap()
        .finalizes
        .insert(id.to_string(), VecDeque::from([count_mismatch(2, 5)]));
    let url = start_hub(hub.clone()).await;
    let pool = pool_for(&url);
    write_events(tmp.path(), id, 5);
    // An ended session whose five records this daemon counts as acknowledged
    // (the hub's acknowledgement of records 3-5 was lost).
    write_outbox(
        tmp.path(),
        id,
        &OutboxState {
            acked: 5,
            registered: true,
            ..OutboxState::default()
        },
    );
    let upstream = start(
        tmp.path(),
        &pool,
        Sessions {
            ended: vec![id.to_string()],
        },
        config(),
    );
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    let finalized = wait_until(Duration::from_secs(20), || {
        read_outbox(tmp.path(), id, "hub").is_some_and(|outbox| outbox.finalized)
    })
    .await;
    let outbox = read_outbox(tmp.path(), id, "hub").unwrap_or_default();
    assert_eq!(
        outbox.abandoned, None,
        "finalize refused: {:?}",
        outbox.abandoned
    );
    assert!(
        finalized,
        "the recording is finalized after the resumed upload"
    );
    let hub = hub.lock().unwrap();
    assert_eq!(
        hub.held.get(id).copied(),
        Some(5),
        "records 3-5 were sent again"
    );
    assert!(
        hub.appends.iter().all(|(r, last)| r != id || *last > 2),
        "the upload resumed from the server's number, not from the start: {:?}",
        hub.appends
    );
    drop(hub);
    upstream.shutdown();
    pool.shutdown();
}

/// T6 (B4): an upload given up before on a finalize count mismatch is taken
/// up again once at a daemon start: finalized when the server holds fewer
/// records; given up again, cleanly and for good, when it holds more (the
/// file shrank), and not taken up again at the next start.
#[tokio::test(flavor = "current_thread")]
async fn an_upload_given_up_on_a_count_mismatch_is_taken_up_again_once() {
    let _log = TestLog::new("rearm");
    let tmp = tempfile::tempdir().unwrap();
    let hub: Shared = Arc::default();
    let short = "s-short";
    let ahead = "s-ahead";
    {
        let mut hub = hub.lock().unwrap();
        hub.finalizes.insert(short.to_string(), VecDeque::from([count_mismatch(2, 5)]));
        hub.finalizes.insert(ahead.to_string(), VecDeque::from([count_mismatch(9, 5)]));
    }
    let url = start_hub(hub.clone()).await;
    let pool = pool_for(&url);
    let given_up_before = OutboxState {
        acked: 5,
        registered: true,
        abandoned: Some(
            "finalize refused: Conflict: {\"error\":\"final_event_seq does not match server \
             acknowledged_seq\",\"acknowledged_seq\":2,\"received_final_event_seq\":5}"
                .to_string(),
        ),
        ..OutboxState::default()
    };
    for id in [short, ahead] {
        write_events(tmp.path(), id, 5);
        write_outbox(tmp.path(), id, &given_up_before);
    }
    let sessions = || Sessions {
        ended: vec![short.to_string(), ahead.to_string()],
    };
    let upstream = start(tmp.path(), &pool, sessions(), config());
    assert!(hub_online(&pool).await, "the pool connects to the hub");
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), short, "hub").is_some_and(|outbox| outbox.finalized)
        })
        .await,
        "the abandoned upload was not taken up again: {:?}",
        read_outbox(tmp.path(), short, "hub")
    );
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), ahead, "hub").is_some_and(|outbox| {
                outbox.rearmed
                    && outbox
                        .abandoned
                        .as_deref()
                        .is_some_and(|reason| reason.contains("the server holds 9 records"))
            })
        })
        .await,
        "the upload whose server is ahead is given up again, saying both numbers: {:?}",
        read_outbox(tmp.path(), ahead, "hub")
    );
    upstream.shutdown();

    // The next start does not take it up again: no loop.
    let finalizes_before = hub.lock().unwrap().finalized.iter().filter(|(r, _)| r == ahead).count();
    let again = start(tmp.path(), &pool, sessions(), config());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let finalizes_after = hub.lock().unwrap().finalized.iter().filter(|(r, _)| r == ahead).count();
    assert_eq!(
        finalizes_after, finalizes_before,
        "an upload given up again after its re-arm was taken up a second time"
    );
    again.shutdown();
    pool.shutdown();
}
