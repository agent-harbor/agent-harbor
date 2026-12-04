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
//! The re-registration tests also use the stand-in, as a recorder of what the
//! daemon sends, with a fixed `LocalSessions` in place of the daemon's REST
//! state: what they measure is when the daemon registers a session again
//! (a model learned late, a change of upgrade marks), which needs the
//! session's description to change on cue — a real daemon's would change
//! only by launching an agent and installing a newer build under it.
//!
//! Each test writes its tracing output to its own log file and prints the path
//! and size only on failure.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_rest_api_contract::{
    DaemonDiffAnswer, DirectSessionDaemon, DirectSessionRegistration, SessionEvent, SessionStatus,
};
use ah_rest_server::daemon_channel::DaemonChannels;
use ah_server::direct_upstream::{
    DirectUpstream, DirectUpstreamConfig, LocalSessions, outbox_path, read_outbox,
};
use ah_server::server_pool::{CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig};
use ah_server::upload_refusal::upload_stopped;
use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post, put};
use futures_util::StreamExt as _;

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

    /// Everything logged so far (the writer is unbuffered).
    fn contents(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }

    /// The logged lines that contain every one of `needles`.
    fn lines_with(&self, needles: &[&str]) -> Vec<String> {
        self.contents()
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
            ..DirectSessionRegistration::bare(SessionStatus::Running)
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    start_server_on(listener, append_status, counts)
}

/// [`start_server`] on `listener`.
fn start_server_on(
    listener: tokio::net::TcpListener,
    append_status: StatusCode,
    counts: Arc<Counts>,
) -> String {
    let registrations = counts.clone();
    let appends = counts;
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

fn pool_for(url: Option<&str>) -> ServerConnectionPool {
    pool_with_servers(&url.map(|url| vec![("hub", url)]).unwrap_or_default())
}

/// A pool whose catalog names each `(name, url)` server.
fn pool_with_servers(servers: &[(&str, &str)]) -> ServerConnectionPool {
    let pool = empty_pool();
    pool.reconcile(&catalog_of(servers, None));
    pool
}

/// A pool with no server yet; a later `reconcile` with [`catalog_of`] adds
/// some, as a catalog edit (`ah servers add`) does in a running daemon.
fn empty_pool() -> ServerConnectionPool {
    let config = ServerPoolConfig {
        probe_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    };
    ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver))
}

/// A catalog naming each `(name, url)` server, each with `api_key` if given.
fn catalog_of(servers: &[(&str, &str)], api_key: Option<&str>) -> BTreeMap<String, ServerEntry> {
    servers
        .iter()
        .map(|(name, url)| {
            (
                name.to_string(),
                ServerEntry {
                    fallback_urls: Vec::new(),
                    url: url.to_string(),
                    auth_mode: ServerAuthMode::Header,
                    api_key: api_key.map(str::to_string),
                    api_key_file: None,
                    user_id: None,
                    enabled: true,
                    ca_cert_file: None,
                },
            )
        })
        .collect()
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
        reregistration_backoff: Duration::from_millis(50),
        max_reregistration_backoff: Duration::from_millis(400),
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

/// What a stand-in hub saw of one append: when it arrived, the batch's last
/// record (`X-AH-Last-Event-Seq`), and when the hub answered it.
struct TimedAppend {
    arrived: std::time::Instant,
    last_seq: u64,
    answered: Option<std::time::Instant>,
}

/// A stand-in hub that times every append, holding the first one for
/// `hold` before it answers, and acknowledges every batch in full.
async fn start_timing_server(hold: Duration, appends: Arc<Mutex<Vec<TimedAppend>>>) -> String {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(|| async {
                (
                    StatusCode::CREATED,
                    axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                )
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(move |headers: axum::http::HeaderMap| {
                let appends = appends.clone();
                async move {
                    let last_seq = headers
                        .get("x-ah-last-event-seq")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or_default();
                    let index = {
                        let mut appends = appends.lock().unwrap();
                        appends.push(TimedAppend {
                            arrived: std::time::Instant::now(),
                            last_seq,
                            answered: None,
                        });
                        appends.len() - 1
                    };
                    if index == 0 {
                        tokio::time::sleep(hold).await;
                    }
                    appends.lock().unwrap()[index].answered = Some(std::time::Instant::now());
                    axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                        acknowledged_seq: last_seq,
                    })
                    .into_response()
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

/// HHP-M5: an event written while the upload worker is in its pass (its
/// append in flight) is sent as soon as that pass ends, not at the worker's
/// next poll. The wake that announces it (`events_written`) comes while no
/// worker waits, and `Notify::notify_waiters` keeps no permit, so before the
/// fix the worker slept out its whole `poll_interval` (500 ms here) first:
/// 0-500 ms on every live event under steady output.
#[tokio::test(flavor = "current_thread")]
async fn an_event_written_during_an_upload_is_sent_without_waiting_for_the_poll() {
    let _log = TestLog::new("wake-during-pass");
    let hold = Duration::from_millis(200);
    let tmp = tempfile::tempdir().unwrap();
    let appends = Arc::new(Mutex::new(Vec::<TimedAppend>::new()));
    let url = start_timing_server(hold, appends.clone()).await;
    let pool = pool_for(Some(url.as_str()));
    let config = DirectUpstreamConfig {
        poll_interval: Duration::from_millis(500),
        reverse_stream: false,
        ..fast_config()
    };
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        config,
    );
    let session_id = "s-woken";
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        tmp.path().to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let write = |index: u32| {
        let event = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            format!("line {index}"),
            None,
            1_700_000_000_000 + u64::from(index),
        );
        registry.write_event(session_id, &event, index).expect("write an event");
        registry.flush_session(session_id);
    };
    write(0);
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session_id);
    assert!(
        wait_until(Duration::from_secs(10), || !appends
            .lock()
            .unwrap()
            .is_empty())
        .await,
        "the first record is uploaded"
    );

    // The first append is held by the hub: the worker is in its pass. The
    // recorder writes another event and announces it.
    write(1);
    upstream.events_written(session_id);

    assert!(
        wait_until(Duration::from_secs(10), || {
            appends.lock().unwrap().iter().any(|append| append.last_seq >= 2)
        })
        .await,
        "the second record is uploaded"
    );
    let appends = appends.lock().unwrap();
    let first = appends[0].answered.expect("the first append was answered");
    let second = appends
        .iter()
        .find(|append| append.last_seq >= 2)
        .expect("the second record's append")
        .arrived;
    let after = second.saturating_duration_since(first);
    assert_eq!(
        appends[0].last_seq, 1,
        "the first pass sent only the first record"
    );
    assert!(
        after < Duration::from_millis(100),
        "the event written during the pass waited {after:?} after the pass ended \
         (poll interval 500 ms)"
    );
    drop(appends);
    upstream.shutdown();
    pool.shutdown();
}

/// A server that answers every append `404` lost the session each time: the
/// daemon registers it again and resends, as often as the cutover window
/// lets it (FHA-M5, `[hub] cutover-buffer`), then stops the session's upload
/// visibly and sends nothing more (until the daemon starts again).
#[tokio::test(flavor = "current_thread")]
async fn a_session_the_server_keeps_losing_past_the_cutover_window_stops_with_the_marker() {
    let log = TestLog::new("lost-past-the-window");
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
        DirectUpstreamConfig {
            cutover_buffer: Duration::from_secs(1),
            ..fast_config()
        },
    );
    // Wait for the pool to list the server, so the outbox is created for it.
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-lost");

    let stopped = wait_until(Duration::from_secs(20), || {
        upload_stopped(tmp.path(), "s-lost").is_some()
    })
    .await;
    assert!(stopped, "the upload stops once the window has passed");
    let outbox = read_outbox(tmp.path(), "s-lost", "hub").unwrap();
    assert!(
        outbox.reregistrations >= 1,
        "it was registered again within the window"
    );
    assert!(counts.registrations.load(Ordering::SeqCst) >= 2);
    let marker = upload_stopped(tmp.path(), "s-lost").expect("the stop is marked");
    assert_eq!(marker.status, Some(404));
    assert_eq!(marker.server.as_deref(), Some("hub"));
    assert_eq!(
        log.lines_with(&["upstream_session_upload_stopped", "s-lost"]).len(),
        1,
        "the stop is logged once"
    );
    // Nothing more is sent for it.
    let appends = counts.appends.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(counts.appends.load(Ordering::SeqCst), appends);
    upstream.shutdown();
    pool.shutdown();
}

/// A refusal that is not a cutover's (`400`: the request itself is wrong)
/// ends the upload at once, visibly: no re-registration, no retry, and the
/// upload-stopped marker.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_upload_ends_at_once() {
    let _log = TestLog::new("refused-upload");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::BAD_REQUEST, counts.clone()).await;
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
        wait_until(Duration::from_secs(20), || upload_stopped(
            tmp.path(),
            "s-refused"
        )
        .is_some())
        .await
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(counts.registrations.load(Ordering::SeqCst), 1);
    assert_eq!(counts.appends.load(Ordering::SeqCst), 1);
    assert_eq!(
        upload_stopped(tmp.path(), "s-refused").and_then(|m| m.status),
        Some(400)
    );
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

/// How the stand-in hub answers a daemon's reverse stream.
#[derive(Clone, Copy)]
enum ChannelBehaviour {
    /// The real registry: a newer stream of the origin replaces the older one,
    /// which then ends with EOF, as `DaemonChannels::open` makes it.
    Registry,
    /// Ends the response as soon as it starts, with nothing sent.
    ClosesAtOnce,
    /// Sends one event after this long, then ends the response.
    ClosesAfter(Duration),
}

fn channel_response(
    behaviour: ChannelBehaviour,
    channels: &Arc<DaemonChannels>,
) -> axum::response::Response {
    match behaviour {
        ChannelBehaviour::Registry => {
            let opened = channels.open("org", "device-a");
            // The hello the real hub sends first, then nothing, so the stream
            // only ends when a newer stream of the origin replaces it.
            let hello = Event::default()
                .event(ah_rest_api_contract::DAEMON_CHANNEL_HELLO_EVENT)
                .json_data(ah_rest_api_contract::DaemonChannelHello {
                    hub_id: "stand-in-hub".to_string(),
                    generation: opened.guard.generation(),
                })
                .unwrap();
            let requests = futures_util::stream::unfold(opened, |mut opened| async move {
                let _request = opened.requests.recv().await?;
                Some((Ok::<Event, Infallible>(Event::default()), opened))
            });
            let requests =
                futures_util::stream::once(async move { Ok::<Event, Infallible>(hello) })
                    .chain(requests);
            Sse::new(requests)
                .keep_alive(KeepAlive::new().interval(Duration::from_millis(200)))
                .into_response()
        }
        ChannelBehaviour::ClosesAtOnce => {
            ([(header::CONTENT_TYPE, "text/event-stream")], "").into_response()
        }
        ChannelBehaviour::ClosesAfter(after) => {
            let once = futures_util::stream::once(async move {
                tokio::time::sleep(after).await;
                Ok::<Event, Infallible>(Event::default().data("end"))
            });
            Sse::new(once).into_response()
        }
    }
}

/// A stand-in hub: healthy, accepting registrations and appends, and serving
/// the reverse stream as `behaviour` says. It counts the reverse streams opened.
struct Hub {
    url: String,
    channel_opens: Arc<AtomicUsize>,
    counts: Arc<Counts>,
}

impl Hub {
    async fn start(behaviour: ChannelBehaviour) -> Self {
        let channels = Arc::new(DaemonChannels::default());
        let channel_opens = Arc::new(AtomicUsize::new(0));
        let counts = Arc::new(Counts::default());
        let opens = channel_opens.clone();
        let registrations = counts.clone();
        let appends = counts.clone();
        let app = Router::new()
            .route(
                "/api/v1/healthz",
                get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
            )
            .route("/api/v1/metrics/tokens", get(idle_sse))
            .route(
                "/api/v1/daemon-channel",
                get(move || {
                    let channels = channels.clone();
                    let opens = opens.clone();
                    async move {
                        opens.fetch_add(1, Ordering::SeqCst);
                        channel_response(behaviour, &channels)
                    }
                }),
            )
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
                        StatusCode::OK
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            url,
            channel_opens,
            counts,
        }
    }

    fn opens(&self) -> usize {
        self.channel_opens.load(Ordering::SeqCst)
    }

    fn registrations(&self) -> usize {
        self.counts.registrations.load(Ordering::SeqCst)
    }
}

/// A reverse stream the server closes as soon as it opens is reopened after a
/// growing delay, not at wire speed. `fast_config` waits 100 ms, 200 ms, then
/// 200 ms per reopening, so 1.5 s sees about eight opens; reopened at once it
/// sees hundreds.
#[tokio::test(flavor = "current_thread")]
async fn a_reverse_stream_closed_at_once_is_reopened_after_a_growing_backoff() {
    let _log = TestLog::new("channel-closes-at-once");
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(ChannelBehaviour::ClosesAtOnce).await;
    let pool = pool_for(Some(hub.url.as_str()));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || hub.opens() >= 1).await);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let opens = hub.opens();
    assert!(
        (2..=12).contains(&opens),
        "the reverse stream was opened {opens} times in 1.5 s"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A reverse stream that lived past its stability window (a third of the idle
/// timeout) is healthy, so the daemon reopens it at once rather than after a
/// backoff: a stream that ends after 300 ms is reopened about every 300 ms.
#[tokio::test(flavor = "current_thread")]
async fn a_healthy_reverse_stream_that_ends_is_reopened_at_once() {
    let log = TestLog::new("channel-healthy-then-ends");
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(ChannelBehaviour::ClosesAfter(Duration::from_millis(300))).await;
    let pool = pool_for(Some(hub.url.as_str()));
    // The stability window is channel_idle_timeout / 3: 200 ms here.
    let config = DirectUpstreamConfig {
        channel_idle_timeout: Duration::from_millis(600),
        ..fast_config()
    };
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        config,
    );
    assert!(wait_until(Duration::from_secs(10), || hub.opens() >= 1).await);
    tokio::time::sleep(Duration::from_millis(2700)).await;
    // About nine opens in 2.7 s. A backoff applied to every end would leave
    // about five.
    let opens = hub.opens();
    assert!(
        opens >= 8,
        "healthy reverse streams were reopened only {opens} times in 2.7 s"
    );
    upstream.shutdown();
    pool.shutdown();
    // Each end is logged at DEBUG as `upstream_reverse_stream_closed` with how
    // long the stream lived and why it ended (Fleet-Observability.md § 3.2).
    let closed = log.lines_with(&[
        "DEBUG",
        "event=\"upstream_reverse_stream_closed\"",
        "reason=\"eof\"",
    ]);
    assert!(
        closed.len() >= 2 && closed.iter().all(|line| line.contains("lived_ms=")),
        "each end is logged with its lifetime and reason; log: {}",
        log.path.display()
    );
}

/// Two catalog entries that name one server (here the same URL under two
/// names) hold one reverse stream to it. Two would replace each other, each
/// eviction ending the other stream, so the daemon would reconnect endlessly.
#[tokio::test(flavor = "current_thread")]
async fn two_catalog_entries_for_one_server_hold_one_reverse_stream() {
    let _log = TestLog::new("channel-two-entries-one-server");
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(ChannelBehaviour::Registry).await;
    let pool = pool_with_servers(&[("hub", hub.url.as_str()), ("hub-alias", hub.url.as_str())]);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || hub.opens() >= 1).await);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // Nothing replaces the one stream, so exactly one was opened.
    assert_eq!(hub.opens(), 1, "one server, one reverse stream");
    upstream.shutdown();
    pool.shutdown();
}

/// Two catalog entries that reach one server by different addresses (a LAN
/// name and a VPN address, as on a fleet host on 2026-11-04) still hold one
/// reverse stream to it, which stays connected, and the daemon stops logging
/// about it once it settled. With a
/// stream per address, each open evicted the other's and the daemon logged
/// "reverse stream open" about 50 times a second.
#[tokio::test(flavor = "current_thread")]
async fn two_addresses_of_one_server_hold_one_reverse_stream_logged_once() {
    let log = TestLog::new("channel-two-addresses-one-server");
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(ChannelBehaviour::Registry).await;
    let by_name = hub.url.replace("127.0.0.1", "localhost");
    let pool = pool_with_servers(&[("hub", hub.url.as_str()), ("hub-vpn", by_name.as_str())]);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || hub.opens() >= 1).await);
    // Two entries opening at once settle within a few opens: the second
    // learns from the hello that the hub is held, and stands by.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let settled_opens = hub.opens();
    let settled_lines = log.lines_with(&["INFO", "event=\"upstream_reverse_stream_opened\""]).len();
    tokio::time::sleep(Duration::from_millis(3000)).await;
    let opens = hub.opens() - settled_opens;
    let lines =
        log.lines_with(&["INFO", "event=\"upstream_reverse_stream_opened\""]).len() - settled_lines;
    let first_opens = log.lines_with(&["reverse stream open "]).len();
    upstream.shutdown();
    pool.shutdown();
    assert!(
        settled_opens <= 4,
        "the two entries settled only after {settled_opens} opens; log: {}",
        log.path.display()
    );
    assert_eq!(
        opens,
        0,
        "the one reverse stream stays connected: it was opened {opens} more times in 3 s; log: {}",
        log.path.display()
    );
    assert_eq!(
        lines, 0,
        "nothing more about the stream is logged at INFO once it settled"
    );
    assert!(
        first_opens <= 2,
        "each entry announces its first open at most once"
    );
}

/// A daemon that does not hold the machine's reverse stream (a secondary daemon
/// on a custom ACP socket) opens none, and still uploads what it owes: its
/// sessions reach the server, and the stream the primary daemon holds is not
/// replaced.
#[tokio::test(flavor = "current_thread")]
async fn a_daemon_without_the_reverse_stream_opens_none_and_still_uploads() {
    let _log = TestLog::new("no-reverse-stream");
    let tmp = tempfile::tempdir().unwrap();
    let hub = Hub::start(ChannelBehaviour::Registry).await;
    let pool = pool_for(Some(hub.url.as_str()));
    let config = DirectUpstreamConfig {
        reverse_stream: false,
        ..fast_config()
    };
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        config,
    );
    write_events(tmp.path(), "s-secondary", 2);
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-secondary");
    assert!(wait_until(Duration::from_secs(10), || hub.registrations() >= 1).await);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(hub.opens(), 0, "no reverse stream is opened");
    upstream.shutdown();
    pool.shutdown();
}

/// A running session whose model becomes known after its first registration,
/// as when the agent reports the model it selected.
struct LearningSessions {
    model: Mutex<String>,
    /// `runner_behind` and `agent_upgrade_pending`, as the daemon judges them.
    marks: Mutex<(bool, bool)>,
}

#[async_trait::async_trait]
impl LocalSessions for LearningSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        let (runner_behind, agent_upgrade_pending) = *self.marks.lock().unwrap();
        Some(DirectSessionRegistration {
            agent: Some("claude".to_string()),
            agent_version: Some("1.4.0".to_string()),
            model: Some(self.model.lock().unwrap().clone()),
            host: Some("build-07".to_string()),
            description: Some("  nightly triage  ".to_string()),
            runner_behind,
            agent_upgrade_pending,
            ..DirectSessionRegistration::bare(SessionStatus::Running)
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
        session_id: &str,
        query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.files(session_id, query).await
    }
    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_metadata(session_id, path, query).await
    }
    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_content(session_id, path, query).await
    }
    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_diff(session_id, path, query).await
    }
    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        RunningSessions.subscribe_pty(session_id).await
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

/// A stand-in server that keeps the body of every registration.
async fn start_recording_server(bodies: Arc<Mutex<Vec<serde_json::Value>>>) -> String {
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
            put(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let bodies = bodies.clone();
                async move {
                    bodies.lock().unwrap().push(body);
                    (
                        StatusCode::CREATED,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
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

/// The registration names the session's host, agent version and trimmed
/// description, and leaves out a launch-time stand-in model (`default`); once
/// the model is known the daemon registers the session again with it — an
/// identity change re-registers, not only a status change — and an unchanged
/// session is not registered again (`specs/Auto-Daemonization.md` § AHR
/// streaming upstream, step 0; AD-AREQ6).
#[tokio::test(flavor = "current_thread")]
async fn a_session_is_registered_again_when_its_identity_changes() {
    let _log = TestLog::new("identity-reregistration");
    let tmp = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let url = start_recording_server(bodies.clone()).await;
    let pool = pool_for(Some(&url));
    let local = Arc::new(LearningSessions {
        model: Mutex::new("default".to_string()),
        marks: Mutex::new((false, false)),
    });
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        local.clone(),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-identity");
    assert!(
        wait_until(Duration::from_secs(20), || !bodies
            .lock()
            .unwrap()
            .is_empty())
        .await,
        "the session is registered"
    );
    let first = bodies.lock().unwrap()[0].clone();
    assert_eq!(first["host"], "build-07", "{first}");
    assert_eq!(first["agentVersion"], "1.4.0", "{first}");
    assert_eq!(first["description"], "nightly triage", "{first}");
    assert!(
        first.get("model").is_none(),
        "a stand-in model is not sent: {first}"
    );

    // Unchanged: no second registration.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        bodies.lock().unwrap().len(),
        1,
        "an unchanged session is not registered again"
    );

    *local.model.lock().unwrap() = "opus".to_string();
    assert!(
        wait_until(Duration::from_secs(20), || bodies.lock().unwrap().len()
            >= 2)
        .await,
        "a model learned later registers the session again"
    );
    let second = bodies.lock().unwrap()[1].clone();
    assert_eq!(second["model"], "opus", "{second}");
    assert_eq!(second["host"], "build-07", "{second}");
    upstream.shutdown();
    pool.shutdown();
}

/// The upgrade marks the daemon judges for a session go to the hub with its
/// registration, sent only when set; a change of either registers the
/// session again, so the hub lists what the daemon sees now
/// (`specs/Live-Upgrades.md` § Display).
#[tokio::test]
async fn a_session_is_registered_again_when_its_upgrade_state_changes() {
    let _log = TestLog::new("upgrade-marks-reregistration");
    let tmp = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let url = start_recording_server(bodies.clone()).await;
    let pool = pool_for(Some(&url));
    let local = Arc::new(LearningSessions {
        model: Mutex::new("opus".to_string()),
        marks: Mutex::new((false, false)),
    });
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        local.clone(),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-marks");
    let registered = |count: usize| {
        let bodies = bodies.clone();
        move || bodies.lock().unwrap().len() >= count
    };
    assert!(
        wait_until(Duration::from_secs(20), registered(1)).await,
        "the session is registered"
    );
    let first = bodies.lock().unwrap()[0].clone();
    for field in ["runnerBehind", "agentUpgradePending"] {
        assert!(
            first.get(field).is_none(),
            "an unset mark is not sent: {first}"
        );
    }

    *local.marks.lock().unwrap() = (true, false);
    assert!(
        wait_until(Duration::from_secs(20), registered(2)).await,
        "a runner found behind registers the session again"
    );
    let second = bodies.lock().unwrap()[1].clone();
    assert_eq!(second["runnerBehind"], true, "{second}");
    assert!(second.get("agentUpgradePending").is_none(), "{second}");

    *local.marks.lock().unwrap() = (true, true);
    assert!(
        wait_until(Duration::from_secs(20), registered(3)).await,
        "an agent upgrade found pending registers the session again"
    );
    let third = bodies.lock().unwrap()[2].clone();
    assert_eq!(third["agentUpgradePending"], true, "{third}");

    // Unchanged: no further registration.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        bodies.lock().unwrap().len(),
        3,
        "unchanged marks are not sent again"
    );
    upstream.shutdown();
    pool.shutdown();
}

// ---------------------------------------------------------------------------
// What the daemon logs about its sessions upstream
//
// `specs/Logging-Guidelines.md` § Log Levels: a session becoming known to a
// server is a lifecycle state change (INFO), a failure retried automatically
// is a WARN, and a fallback that loses information is a WARN. These tests pin
// the events an operator greps the daemon log for when a session is missing
// from the hub, and that no credential reaches that log.
// ---------------------------------------------------------------------------

/// A session described by a fixed registration, or not described at all
/// (`None`: the daemon has no record of it, as when its REST state cannot
/// answer for it).
struct DescribedSessions(Option<DirectSessionRegistration>);

#[async_trait::async_trait]
impl LocalSessions for DescribedSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        self.0.clone()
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
        session_id: &str,
        query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.files(session_id, query).await
    }
    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_metadata(session_id, path, query).await
    }
    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_content(session_id, path, query).await
    }
    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_diff(session_id, path, query).await
    }
    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        RunningSessions.subscribe_pty(session_id).await
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

/// A fully identified session: host, agent with version and model, and a
/// description.
fn identified(description: &str) -> DirectSessionRegistration {
    DirectSessionRegistration {
        agent: Some("claude".to_string()),
        agent_version: Some("1.4.0".to_string()),
        model: Some("opus".to_string()),
        host: Some("build-07".to_string()),
        description: Some(description.to_string()),
        ..DirectSessionRegistration::bare(SessionStatus::Running)
    }
}

/// A stand-in server whose first `failures` registrations answer `503`, and
/// every later one `201`. Appends are accepted.
async fn start_flaky_registration_server(failures: usize, counts: Arc<Counts>) -> String {
    let registrations = counts.clone();
    let appends = counts;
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
                    let seen = counts.registrations.fetch_add(1, Ordering::SeqCst);
                    if seen < failures {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    (
                        StatusCode::CREATED,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(move || {
                let counts = appends.clone();
                async move {
                    let seq = counts.appends.fetch_add(1, Ordering::SeqCst) + 1;
                    axum::Json(serde_json::json!({"acknowledgedSeq": seq * 1000}))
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

/// A registration the server accepted is logged once, at INFO, as
/// `upstream_session_registered` with what the server now knows of the
/// session: its status, host and agent. An unchanged session is not logged
/// again.
#[tokio::test(flavor = "current_thread")]
async fn an_accepted_registration_is_logged_with_what_the_server_was_told() {
    let log = TestLog::new("registration-logged");
    let tmp = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let url = start_recording_server(bodies.clone()).await;
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(DescribedSessions(Some(identified("nightly triage")))),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-logged");
    assert!(
        wait_until(Duration::from_secs(20), || !bodies
            .lock()
            .unwrap()
            .is_empty())
        .await,
        "the session is registered"
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    let registered = log.lines_with(&["upstream_session_registered", "session_id=s-logged"]);
    assert_eq!(registered.len(), 1, "logged once: {registered:#?}");
    let line = &registered[0];
    assert!(line.contains(" INFO "), "{line}");
    for field in [
        "server=hub",
        "status=running",
        "host=build-07",
        "agent=claude",
        "agent_version=1.4.0",
        "local_record=true",
    ] {
        assert!(line.contains(field), "missing {field}: {line}");
    }
    assert!(
        !log.contents().contains("nightly triage"),
        "the description is sent to the server, never logged"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// Every registration names the daemon that sends it (Fleet-Observability.md
/// D6), the one the daemon can describe and the bare one it cannot alike,
/// and the daemon's log says which daemon it told the server.
#[tokio::test(flavor = "current_thread")]
async fn a_registration_names_the_daemon_that_sends_it() {
    let log = TestLog::new("registration-names-daemon");
    let daemon = DirectSessionDaemon {
        version: Some("0.6.16-dev+3c6591578f".to_string()),
        commit: Some("3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d".to_string()),
        instance: Some("agent-harbor-db613607".to_string()),
    };
    for (session_id, described) in [
        ("s-described", Some(identified("described"))),
        ("s-bare", None),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let url = start_recording_server(bodies.clone()).await;
        let pool = pool_for(Some(&url));
        let upstream = DirectUpstream::start(
            pool.clone(),
            tmp.path().to_path_buf(),
            "device-a".to_string(),
            Arc::new(DescribedSessions(described)),
            DirectUpstreamConfig {
                daemon: daemon.clone(),
                ..fast_config()
            },
        );
        assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
        upstream.session_started(session_id);
        assert!(
            wait_until(Duration::from_secs(20), || {
                !log.lines_with(&[
                    "upstream_session_registered",
                    &format!("session_id={session_id}"),
                ])
                .is_empty()
            })
            .await,
            "{session_id} is registered; log: {}",
            log.path.display()
        );
        let body = bodies.lock().unwrap()[0].clone();
        assert_eq!(
            body["daemonVersion"], "0.6.16-dev+3c6591578f",
            "{session_id}: {body}"
        );
        assert_eq!(
            body["daemonCommit"], "3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d",
            "{session_id}: {body}"
        );
        assert_eq!(
            body["daemonInstance"], "agent-harbor-db613607",
            "{session_id}: {body}"
        );
        let line = log
            .lines_with(&[
                "upstream_session_registered",
                &format!("session_id={session_id}"),
            ])
            .remove(0);
        for field in [
            "daemon_version=0.6.16-dev+3c6591578f",
            "daemon_commit=3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d",
            "daemon_instance=agent-harbor-db613607",
        ] {
            assert!(
                line.contains(field),
                "{session_id}: missing {field}: {line}"
            );
        }
        upstream.shutdown();
        pool.shutdown();
    }
}

/// A daemon that does not know its commit says so in its log rather than
/// leaving the field out, and sends none.
#[tokio::test(flavor = "current_thread")]
async fn a_daemon_without_a_commit_registers_it_as_not_reported() {
    let log = TestLog::new("registration-daemon-no-commit");
    let tmp = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let url = start_recording_server(bodies.clone()).await;
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(DescribedSessions(Some(identified("no commit")))),
        DirectUpstreamConfig {
            daemon: DirectSessionDaemon {
                version: Some("0.6.16".to_string()),
                commit: None,
                instance: Some("primary".to_string()),
            },
            ..fast_config()
        },
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-no-commit");
    assert!(
        wait_until(Duration::from_secs(20), || !bodies
            .lock()
            .unwrap()
            .is_empty())
        .await,
        "the session is registered"
    );
    let body = bodies.lock().unwrap()[0].clone();
    assert!(body.get("daemonCommit").is_none(), "{body}");
    assert_eq!(body["daemonInstance"], "primary", "{body}");
    assert!(
        wait_until(Duration::from_secs(5), || {
            !log.lines_with(&["upstream_session_registered", "session_id=s-no-commit"])
                .is_empty()
        })
        .await
    );
    let line = log
        .lines_with(&["upstream_session_registered", "session_id=s-no-commit"])
        .remove(0);
    assert!(line.contains("daemon_commit=not reported"), "{line}");
    upstream.shutdown();
    pool.shutdown();
}

/// A registration that fails and is retried warns once — not once per
/// retry — naming the error, and the registration that finally succeeds says
/// it recovered.
#[tokio::test(flavor = "current_thread")]
async fn a_failing_registration_warns_once_per_streak_and_logs_its_recovery() {
    let log = TestLog::new("registration-failure-streak");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let failures = 4;
    let url = start_flaky_registration_server(failures, counts.clone()).await;
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(DescribedSessions(Some(identified("flaky")))),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-flaky");
    assert!(
        wait_until(Duration::from_secs(20), || {
            !log.lines_with(&["upstream_session_registered", "session_id=s-flaky"])
                .is_empty()
        })
        .await,
        "the session is registered after {failures} failures"
    );
    assert!(counts.registrations.load(Ordering::SeqCst) > failures);
    let warned = log.lines_with(&["upstream_session_registration_failed", "session_id=s-flaky"]);
    assert_eq!(
        warned.iter().filter(|line| line.contains(" WARN ")).count(),
        1,
        "one warning for the whole streak: {warned:#?}"
    );
    assert!(warned[0].contains("server=hub"), "{}", warned[0]);
    assert!(
        warned[0].contains("503"),
        "the error is named: {}",
        warned[0]
    );
    let registered = log.lines_with(&["upstream_session_registered", "session_id=s-flaky"]);
    assert!(
        registered[0].contains("recovered=true"),
        "{}",
        registered[0]
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A session the daemon has no record of is still registered (AD-AREQ1), but
/// with no host and no agent; that loss is a WARN naming why, so a hub entry
/// with no host can be traced to it.
#[tokio::test(flavor = "current_thread")]
async fn a_session_registered_without_its_local_record_warns_what_is_missing() {
    let log = TestLog::new("registration-without-record");
    let tmp = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let url = start_recording_server(bodies.clone()).await;
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(DescribedSessions(None)),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-unknown");
    assert!(
        wait_until(Duration::from_secs(20), || !bodies
            .lock()
            .unwrap()
            .is_empty())
        .await,
        "the session is still registered"
    );
    // The server records the body before the daemon reads its answer and
    // logs: wait for the line itself.
    assert!(
        wait_until(Duration::from_secs(10), || {
            !log.lines_with(&["upstream_session_registered", "session_id=s-unknown"])
                .is_empty()
        })
        .await,
        "the registration is logged"
    );
    let registered = log.lines_with(&["upstream_session_registered", "session_id=s-unknown"]);
    assert_eq!(registered.len(), 1, "{registered:#?}");
    let line = &registered[0];
    assert!(line.contains(" WARN "), "{line}");
    assert!(line.contains("local_record=false"), "{line}");
    assert!(line.contains("host=not reported"), "{line}");
    upstream.shutdown();
    pool.shutdown();
}

/// When a session starts, the daemon logs which servers it is owed to — or
/// that it stays local because no server is configured — so "why is this
/// session not on the hub" starts from one line.
#[tokio::test(flavor = "current_thread")]
async fn a_session_start_logs_the_servers_it_is_owed_to() {
    let log = TestLog::new("session-owed");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::OK, counts).await;
    let pool = pool_with_servers(&[("hub", url.as_str()), ("lab", url.as_str())]);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || pool.status().len() == 2).await);
    upstream.session_started("s-owed");
    let owed = log.lines_with(&["upstream_session_owed", "session_id=s-owed"]);
    assert_eq!(owed.len(), 1, "{owed:#?}");
    assert!(owed[0].contains(" INFO "), "{}", owed[0]);
    assert!(owed[0].contains("servers=hub,lab"), "{}", owed[0]);
    upstream.shutdown();
    pool.shutdown();

    let local_pool = pool_for(None);
    let local = DirectUpstream::start(
        local_pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    local.session_started("s-local-only");
    let stays = log.lines_with(&["upstream_session_owed", "session_id=s-local-only"]);
    assert_eq!(stays.len(), 1, "{stays:#?}");
    assert!(stays[0].contains("no server is configured"), "{}", stays[0]);
    local.shutdown();
    local_pool.shutdown();
}

/// A server that joins the pool while a session runs is owed that session
/// from then on: its upload worker creates the outbox `session_started` would
/// have, and logs that once per session and server,
/// `upstream_session_owed_late`. The session is not reported as not owed.
#[tokio::test(flavor = "current_thread")]
async fn a_live_session_a_later_server_is_owed_is_reported_once() {
    let log = TestLog::new("session-owed-late");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::OK, counts).await;
    let pool = empty_pool();
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    upstream.session_started("s-early");
    pool.reconcile(&catalog_of(&[("late", url.as_str())], None));
    assert!(
        wait_until(Duration::from_secs(20), || {
            !log.lines_with(&["upstream_session_owed_late", "session_id=s-early"]).is_empty()
        })
        .await,
        "the late server's claim on the session is reported"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    let reported = log.lines_with(&["upstream_session_owed_late", "session_id=s-early"]);
    assert_eq!(reported.len(), 1, "reported once: {reported:#?}");
    assert!(reported[0].contains(" INFO "), "{}", reported[0]);
    assert!(reported[0].contains("server=late"), "{}", reported[0]);
    let not_owed = log.lines_with(&["upstream_session_not_owed", "session_id=s-early"]);
    assert!(not_owed.is_empty(), "{not_owed:#?}");
    let outbox = read_outbox(tmp.path(), "s-early", "late");
    assert!(
        outbox.as_ref().is_some_and(|o| !o.finalized && o.abandoned.is_none()),
        "{outbox:?}"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// AD-AREQ1 and AD-AREQ5: every session that runs on this machine is made
/// known to each server it is connected to, including a server added to the
/// catalog while the session runs
/// (`issues/2026-11-03-a-server-added-while-a-session-runs-is-never-sent-that-session.org`).
#[tokio::test(flavor = "current_thread")]
async fn a_server_added_while_a_session_runs_is_sent_that_session() {
    let _log = TestLog::new("late-server-gets-session");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::OK, counts.clone()).await;
    let pool = empty_pool();
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    write_events(tmp.path(), "s-early", 2);
    upstream.session_started("s-early");
    pool.reconcile(&catalog_of(&[("late", url.as_str())], None));
    assert!(
        wait_until(Duration::from_secs(20), || counts
            .registrations
            .load(Ordering::SeqCst)
            >= 1)
        .await,
        "the running session is registered with the server added after it started"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// AD-AREQ2 for a server added while a session runs: the server is owed the
/// session from when it joins, even while it is down, so it is sent the
/// session when it comes up although the session ended in the meantime.
#[tokio::test(flavor = "current_thread")]
async fn a_server_added_while_a_session_runs_and_down_until_it_ended_is_sent_that_session() {
    let _log = TestLog::new("late-server-down");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    // Reserve a port nothing listens on until the server comes up.
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = reserved.local_addr().unwrap();
    drop(reserved);
    let url = format!("http://{addr}");
    let pool = empty_pool();
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    write_events(tmp.path(), "s-early", 2);
    upstream.session_started("s-early");
    pool.reconcile(&catalog_of(&[("late", url.as_str())], None));
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), "s-early", "late").is_some()
        })
        .await,
        "the server is owed the running session while it is down"
    );
    upstream.session_disconnected("s-early");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    start_server_on(listener, StatusCode::OK, counts.clone());
    assert!(
        wait_until(Duration::from_secs(30), || counts
            .registrations
            .load(Ordering::SeqCst)
            >= 1)
        .await,
        "the session is registered with the server once it is up"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A live session a server holds no outbox for is claimed by that server's
/// worker on every pass, not only when the pass reaches it: a pass stops at
/// the first session whose upload fails for a reason about the server (here
/// `503`, which a server answers every request alike), so a later session
/// would wait unclaimed and, ending meanwhile, never be sent there. Here the
/// later session's outbox could not be written when it started (as for one
/// that started before the server joined, the server's worker is the only
/// one left to write it) while the earlier session's uploads keep failing.
/// (A `500` would not do: a pass goes on past a session the server answers
/// `500`, and would reach the later one without the claim.)
#[tokio::test(flavor = "current_thread")]
async fn a_live_session_is_claimed_though_an_earlier_sessions_upload_keeps_failing() {
    let log = TestLog::new("claim-behind-failing-session");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::SERVICE_UNAVAILABLE, counts.clone()).await;
    let pool = pool_with_servers(&[("hub", url.as_str())]);
    assert!(
        wait_until(Duration::from_secs(20), || {
            pool.status_of("hub").is_some_and(|status| {
                status.state == ah_server::server_pool::ConnectionState::Online
            })
        })
        .await,
        "the server comes online"
    );
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    write_events(tmp.path(), "s-a-failing", 2);
    write_events(tmp.path(), "s-b-later", 2);
    // A file where the outbox directory goes: the outbox cannot be written.
    let blocker = outbox_path(tmp.path(), "s-b-later", "hub").parent().unwrap().to_path_buf();
    std::fs::write(&blocker, b"").unwrap();
    upstream.session_started("s-a-failing");
    upstream.session_started("s-b-later");
    assert_eq!(read_outbox(tmp.path(), "s-b-later", "hub"), None);
    assert!(
        wait_until(Duration::from_secs(20), || counts
            .appends
            .load(Ordering::SeqCst)
            >= 2)
        .await,
        "the earlier session's upload is retried"
    );
    std::fs::remove_file(&blocker).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || {
            read_outbox(tmp.path(), "s-b-later", "hub").is_some()
        })
        .await,
        "the later session is claimed while the earlier one keeps failing"
    );
    let claimed = log.lines_with(&["upstream_session_owed_late", "session_id=s-b-later"]);
    assert_eq!(claimed.len(), 1, "{claimed:#?}");
    upstream.shutdown();
    pool.shutdown();
}

/// A stand-in server that registers every session and answers every append
/// `500`, recording the session of each request: it refuses each session's upload as the
/// fleet hub refused one session's on 2026-11-15 while the others were fine.
async fn start_failing_upload_server(
    registered: Arc<Mutex<Vec<String>>>,
    appended: Arc<Mutex<Vec<String>>>,
) -> String {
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
                move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let registered = registered.clone();
                    async move {
                        registered.lock().unwrap().push(id);
                        (
                            StatusCode::CREATED,
                            axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                        )
                    }
                },
            ),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(
                move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let appended = appended.clone();
                    async move {
                        appended.lock().unwrap().push(id);
                        StatusCode::INTERNAL_SERVER_ERROR.into_response()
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

/// A session whose upload the server keeps answering `5xx` is retried, but
/// it does not hold back the sessions after it: they are still registered
/// with the server. Fails if a pass stops at the failing session — then every
/// session sorted after it waits for as long as the server keeps refusing
/// it, which kept a fleet host's later sessions off the hub for 37 hours
/// (issue `2026-11-17-one-session-the-hub-keeps-answering-500-holds-back-every-session-after-it`).
#[tokio::test(flavor = "current_thread")]
async fn a_session_the_server_keeps_answering_5xx_does_not_hold_back_the_sessions_after_it() {
    let _log = TestLog::new("5xx-session-holds-back-nothing");
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(Vec::new()));
    let appended = Arc::new(Mutex::new(Vec::new()));
    let url = start_failing_upload_server(registered.clone(), appended.clone()).await;
    let pool = pool_with_servers(&[("hub", url.as_str())]);
    assert!(
        wait_until(Duration::from_secs(20), || {
            pool.status_of("hub").is_some_and(|status| {
                status.state == ah_server::server_pool::ConnectionState::Online
            })
        })
        .await,
        "the server comes online"
    );
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    // Sorted before the other, so a pass reaches it first.
    write_events(tmp.path(), "s-a-failing", 2);
    write_events(tmp.path(), "s-b-later", 2);
    upstream.session_started("s-a-failing");
    upstream.session_started("s-b-later");
    assert!(
        wait_until(Duration::from_secs(20), || {
            registered.lock().unwrap().iter().any(|id| id == "s-b-later")
        })
        .await,
        "the later session is registered while the earlier one keeps failing: {:?}",
        registered.lock().unwrap()
    );
    assert!(
        registered.lock().unwrap().iter().any(|id| id == "s-a-failing"),
        "the failing session was tried first"
    );
    assert!(
        wait_until(Duration::from_secs(20), || {
            appended.lock().unwrap().iter().filter(|id| *id == "s-a-failing").count() >= 2
        })
        .await,
        "the failing session's upload is retried: {:?}",
        appended.lock().unwrap()
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A stand-in for an overloaded hub: it accepts every registration at once,
/// records the session of each, and does not answer the appends of
/// `slow_session` within any request timeout. Other sessions' appends are
/// answered `500`.
async fn start_stalling_upload_server(
    slow_session: &'static str,
    registered: Arc<Mutex<Vec<String>>>,
) -> String {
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
                move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let registered = registered.clone();
                    async move {
                        registered.lock().unwrap().push(id);
                        (
                            StatusCode::CREATED,
                            axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                        )
                    }
                },
            ),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(
                move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                    if id == slow_session {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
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

/// A session whose upload times out does not keep the live sessions after
/// it off the server: they are registered while it keeps timing out. Fails
/// if a pass that stops at a timeout starts again at the same session, as it
/// did when the hub stalled on 2026-11-25: every live session sorted after
/// the first that timed out stayed unknown to the hub (`404`) for hours,
/// on every host (issue
/// `2026-11-26-live-sessions-sorted-after-a-timed-out-upload-are-never-registered-with-the-hub`).
#[tokio::test(flavor = "current_thread")]
async fn a_session_whose_upload_times_out_does_not_keep_later_sessions_unregistered() {
    let _log = TestLog::new("timed-out-upload-holds-back-nothing");
    let tmp = tempfile::tempdir().unwrap();
    let registered = Arc::new(Mutex::new(Vec::new()));
    let url = start_stalling_upload_server("s-a-slow", registered.clone()).await;
    let pool = pool_with_servers(&[("hub", url.as_str())]);
    assert!(
        wait_until(Duration::from_secs(20), || {
            pool.status_of("hub").is_some_and(|status| {
                status.state == ah_server::server_pool::ConnectionState::Online
            })
        })
        .await,
        "the server comes online"
    );
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        DirectUpstreamConfig {
            request_timeout: Duration::from_millis(300),
            ..fast_config()
        },
    );
    // Sorted before the others, so a pass reaches it first.
    write_events(tmp.path(), "s-a-slow", 2);
    upstream.session_started("s-a-slow");
    assert!(
        wait_until(Duration::from_secs(20), || {
            registered.lock().unwrap().iter().any(|id| id == "s-a-slow")
        })
        .await,
        "the slow session is registered"
    );
    // Launched while the slow session's upload keeps timing out.
    for later in ["s-b-later", "s-c-later"] {
        write_events(tmp.path(), later, 2);
        upstream.session_started(later);
    }
    assert!(
        wait_until(Duration::from_secs(10), || {
            let registered = registered.lock().unwrap();
            ["s-b-later", "s-c-later"]
                .iter()
                .all(|later| registered.iter().any(|id| id == later))
        })
        .await,
        "the later sessions are registered while the slow one times out: {:?}",
        registered.lock().unwrap()
    );
    for later in ["s-b-later", "s-c-later"] {
        assert!(
            read_outbox(tmp.path(), later, "hub").is_some_and(|outbox| outbox.registered),
            "{later}'s outbox says the server accepted its registration"
        );
    }
    assert!(
        read_outbox(tmp.path(), "s-a-slow", "hub").is_none_or(|outbox| outbox.acked == 0),
        "the slow session's upload never completed"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A server removed from the catalog and added again while a session runs
/// keeps the outbox it had: a settled one is not reset to owe the session
/// again, and the session is not sent there again.
#[tokio::test(flavor = "current_thread")]
async fn a_server_added_again_keeps_the_settled_outbox_it_had() {
    let log = TestLog::new("late-server-settled");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::OK, counts.clone()).await;
    let pool = empty_pool();
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    write_events(tmp.path(), "s-settled", 2);
    let path = outbox_path(tmp.path(), "s-settled", "late");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let settled = br#"{"acked":2,"finalized":false,"abandoned":"refused","reregistrations":0}"#;
    std::fs::write(&path, settled).unwrap();
    upstream.session_started("s-settled");
    pool.reconcile(&catalog_of(&[("late", url.as_str())], None));
    assert!(
        wait_until(Duration::from_secs(20), || {
            pool.status_of("late").is_some_and(|status| {
                status.state == ah_server::server_pool::ConnectionState::Online
            })
        })
        .await,
        "the server comes online"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(std::fs::read(&path).unwrap(), settled.to_vec());
    assert_eq!(counts.registrations.load(Ordering::SeqCst), 0);
    let late = log.lines_with(&["upstream_session_owed_late"]);
    assert!(late.is_empty(), "{late:#?}");
    upstream.shutdown();
    pool.shutdown();
}

/// A URL nothing listens on: a server that stays offline.
async fn closed_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

/// Whether a session that ended before a server joined is sent to it is an
/// open product decision (the issue above): today it is not, and the skip is
/// reported once per session and server, `upstream_session_not_owed`. The
/// session stays tracked here because the offline `hub` is still owed it.
#[tokio::test(flavor = "current_thread")]
async fn an_ended_session_is_not_sent_to_a_server_added_after_it_ended() {
    let log = TestLog::new("session-not-owed");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::OK, counts.clone()).await;
    let offline = closed_url().await;
    let pool = pool_with_servers(&[("hub", offline.as_str())]);
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || pool.status().len() == 1).await);
    write_events(tmp.path(), "s-ended", 2);
    upstream.session_started("s-ended");
    upstream.session_disconnected("s-ended");
    pool.reconcile(&catalog_of(
        &[("hub", offline.as_str()), ("late", url.as_str())],
        None,
    ));
    assert!(
        wait_until(Duration::from_secs(20), || {
            !log.lines_with(&["upstream_session_not_owed", "session_id=s-ended"]).is_empty()
        })
        .await,
        "the skip is reported"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    let reported = log.lines_with(&["upstream_session_not_owed", "session_id=s-ended"]);
    assert_eq!(reported.len(), 1, "reported once: {reported:#?}");
    assert!(reported[0].contains(" WARN "), "{}", reported[0]);
    assert!(reported[0].contains("server=late"), "{}", reported[0]);
    let late = log.lines_with(&["upstream_session_owed_late"]);
    assert!(late.is_empty(), "{late:#?}");
    assert_eq!(read_outbox(tmp.path(), "s-ended", "late"), None);
    assert_eq!(counts.registrations.load(Ordering::SeqCst), 0);
    upstream.shutdown();
    pool.shutdown();
}

/// No credential reaches the daemon log: not the catalog entry's API key, not
/// a token the operator pasted into a description, not one a refusing server
/// echoes back (`specs/Logging-Guidelines.md` § Sensitive Data Handling).
#[tokio::test(flavor = "current_thread")]
async fn the_upstream_log_never_carries_a_credential() {
    const API_KEY: &str = "ahpx_canary0123456789abcdef";
    const PASTED: &str = "ahps_canary0123456789abcdef";
    const DESCRIPTION: &str = "triage the canary build";
    let log = TestLog::new("no-credentials");
    let tmp = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(serde_json::json!({
                        "code": "busy",
                        "message": format!("try again; your key {API_KEY} is fine"),
                    })),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let pool = empty_pool();
    pool.reconcile(&catalog_of(&[("hub", url.as_str())], Some(API_KEY)));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(DescribedSessions(Some(identified(&format!(
            "{DESCRIPTION} token {PASTED}"
        ))))),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-secret");
    assert!(
        wait_until(Duration::from_secs(20), || {
            !log.lines_with(&[
                "upstream_session_registration_failed",
                "session_id=s-secret",
            ])
            .is_empty()
        })
        .await,
        "the failure is logged"
    );
    let contents = log.contents();
    assert!(!contents.contains(API_KEY), "the API key reached the log");
    assert!(
        !contents.contains(PASTED),
        "the pasted token reached the log"
    );
    assert!(
        !contents.contains(DESCRIPTION),
        "the description reached the log"
    );
    assert!(
        !contents.contains("ahpx_"),
        "an ahpx_ token reached the log"
    );
    assert!(
        !contents.contains("ahps_"),
        "an ahps_ token reached the log"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A session as the daemon's REST read path reports it: the latest status its
/// recording holds (`handlers::sessions`: a status event newer than the row's
/// end decides).
struct RecordedSessions {
    recordings: PathBuf,
}

#[async_trait::async_trait]
impl LocalSessions for RecordedSessions {
    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration> {
        let events = ah_rest_server::ahr_events::events_ahr_path(&self.recordings, session_id);
        let status = ah_server::session_adoption::RecordedLifecycle::read(&events)
            .ok()?
            .latest_status?;
        Some(DirectSessionRegistration {
            agent: Some("claude".to_string()),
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
        session_id: &str,
        query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.files(session_id, query).await
    }
    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_metadata(session_id, path, query).await
    }
    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_content(session_id, path, query).await
    }
    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_diff(session_id, path, query).await
    }
    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        RunningSessions.subscribe_pty(session_id).await
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
}

/// What a stand-in hub was sent for its sessions.
#[derive(Default)]
struct HubLedger {
    statuses: Mutex<Vec<String>>,
    appends: AtomicUsize,
    finalizes: AtomicUsize,
}

impl HubLedger {
    fn last_status(&self) -> Option<String> {
        self.statuses.lock().unwrap().last().cloned()
    }
}

/// A stand-in hub that keeps every registration's status, acknowledges every
/// append and seals a recording on finalize, as a hub does.
async fn start_ledger_hub(ledger: Arc<HubLedger>) -> String {
    let (registrations, appends, finalizes) = (ledger.clone(), ledger.clone(), ledger);
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let ledger = registrations.clone();
                async move {
                    let status = body["status"].as_str().unwrap_or_default().to_string();
                    ledger.statuses.lock().unwrap().push(status);
                    (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(move || {
                let ledger = appends.clone();
                async move {
                    if ledger.finalizes.load(Ordering::SeqCst) > 0 {
                        return StatusCode::CONFLICT.into_response();
                    }
                    ledger.appends.fetch_add(1, Ordering::SeqCst);
                    axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                        acknowledged_seq: 0,
                    })
                    .into_response()
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/finalize",
            post(move || {
                let ledger = finalizes.clone();
                async move {
                    ledger.finalizes.fetch_add(1, Ordering::SeqCst);
                    axum::Json(ah_rest_api_contract::RecordingFinalizeResponse {
                        finalized_at: "2026-11-03T06:08:39Z".to_string(),
                    })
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

/// A previous daemon left `session_id` running and owed to the hub; this
/// daemon starts over the same recordings with its upstream, and its startup
/// reconciliation stops the session (no recorder within the grace).
async fn restarted_daemon_stopped(
    recordings: &Path,
    session_id: &str,
    ledger: Arc<HubLedger>,
    config: DirectUpstreamConfig,
) -> (
    DirectUpstream,
    ServerConnectionPool,
    ah_server::recorder::RecordingAggregator,
) {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let started = chrono::Utc::now().timestamp_millis() as u64 - 60_000;
    registry
        .write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Running, started),
            0,
        )
        .unwrap();
    registry.finalize_session(session_id);
    let outbox = outbox_path(recordings, session_id, "hub");
    std::fs::create_dir_all(outbox.parent().unwrap()).unwrap();
    std::fs::write(
        &outbox,
        serde_json::to_vec(&ah_server::direct_upstream::OutboxState::default()).unwrap(),
    )
    .unwrap();

    let url = start_ledger_hub(ledger).await;
    let pool = pool_for(Some(&url));
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    let upstream = DirectUpstream::start(
        pool.clone(),
        recordings.to_path_buf(),
        "device-a".to_string(),
        Arc::new(RecordedSessions {
            recordings: recordings.to_path_buf(),
        }),
        config,
    );
    let aggregator = ah_server::recorder::RecordingAggregator::with_disconnect_grace_for_tests(
        recordings.to_path_buf(),
        Duration::ZERO,
    )
    .with_direct_upstream(Some(upstream.clone()));
    assert_eq!(
        aggregator.mark_stale_recordings_interrupted_for_tests().await,
        1
    );
    (upstream, pool, aggregator)
}

/// The fleet's case (issue 2026-10-31, "Observed on the fleet"): a daemon's
/// start stopped a live session before its recorder came back. The upstream
/// registers the stop but does not finalize the recording while the recorder
/// may still return; when it does, the hub is told the session runs again and
/// keeps taking its records.
#[tokio::test(flavor = "current_thread")]
async fn a_session_stopped_at_startup_is_not_finalized_before_its_recorder_can_return() {
    let _log = TestLog::new("adoption-window");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-live-across-restart";
    let ledger = Arc::new(HubLedger::default());
    let (upstream, pool, aggregator) =
        restarted_daemon_stopped(tmp.path(), session_id, ledger.clone(), fast_config()).await;

    assert!(
        wait_until(Duration::from_secs(20), || ledger.last_status().as_deref()
            == Some("interrupted"))
        .await,
        "the hub is told of the interruption: {:?}",
        ledger.statuses.lock().unwrap()
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        ledger.finalizes.load(Ordering::SeqCst),
        0,
        "the recording is not finalized while the session's recorder may return"
    );

    // The recorder's event producer reconnects with its next event.
    let socket = tmp.path().join("tm.sock");
    let mut listener = ah_ipc::IpcListener::bind(&socket).unwrap();
    let served = aggregator.clone();
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept_with_peer().await.unwrap();
        let _ = served.handle_connection_from(stream, peer).await;
    });
    let mut recorder = ah_ipc::connect(&socket).await.unwrap();
    TaskManagerMessage::RegisterSession(ah_core::task_manager_wire::RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 1,
    })
    .write_to(&mut recorder)
    .await
    .unwrap();
    let appends_before = ledger.appends.load(Ordering::SeqCst);
    let acked_before = read_outbox(tmp.path(), session_id, "hub").map_or(0, |outbox| outbox.acked);
    TaskManagerMessage::SessionEvent(SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        "the operator typed".to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut recorder)
    .await
    .unwrap();

    assert!(
        wait_until(Duration::from_secs(20), || ledger.last_status().as_deref()
            == Some("running"))
        .await,
        "the hub is told the session runs again: {:?}",
        ledger.statuses.lock().unwrap()
    );
    assert!(
        wait_until(Duration::from_secs(20), || ledger
            .appends
            .load(Ordering::SeqCst)
            > appends_before)
        .await,
        "the hub keeps taking the session's records"
    );
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub")
                .is_some_and(|outbox| outbox.acked > acked_before && !outbox.finalized)
        })
        .await,
        "the revived session's new records are acknowledged and its recording stays open"
    );
    assert_eq!(ledger.finalizes.load(Ordering::SeqCst), 0);
    drop(recorder);
    server.abort();
    upstream.shutdown();
    pool.shutdown();
}

/// The window is bounded: a session whose recorder never returns has its
/// recording finalized once the adoption window has passed.
#[tokio::test(flavor = "current_thread")]
async fn a_session_whose_recorder_never_returns_is_finalized_after_the_adoption_window() {
    let _log = TestLog::new("adoption-window-passes");
    let tmp = tempfile::tempdir().unwrap();
    let ledger = Arc::new(HubLedger::default());
    let config = DirectUpstreamConfig {
        adoption_window: Duration::from_millis(1_500),
        ..fast_config()
    };
    let (upstream, pool, _aggregator) =
        restarted_daemon_stopped(tmp.path(), "s-gone", ledger.clone(), config).await;
    assert!(
        wait_until(Duration::from_secs(20), || ledger
            .finalizes
            .load(Ordering::SeqCst)
            > 0)
        .await,
        "the recording is finalized after the window"
    );
    assert!(
        read_outbox(tmp.path(), "s-gone", "hub").is_some_and(|outbox| outbox.finalized),
        "nothing more is owed"
    );
    assert_eq!(ledger.last_status().as_deref(), Some("interrupted"));
    upstream.shutdown();
    pool.shutdown();
}

/// What a stand-in hub that loses a session on finalize was sent.
#[derive(Default)]
struct LosingHub {
    registrations: AtomicUsize,
    appends: AtomicUsize,
    /// The last record of the session the hub holds; it drops to 0 when the
    /// hub loses the session.
    held: AtomicU64,
    /// How many of the next finalizes find the session lost (`404`).
    losses_left: AtomicUsize,
    /// Finalizes answered `404`.
    lost_finalizes: AtomicUsize,
    /// When each finalize was answered `404`.
    lost_at: Mutex<Vec<std::time::Instant>>,
    /// Finalizes accepted, and what the hub held when it accepted the last.
    finalizes: AtomicUsize,
    sealed_holding: AtomicU64,
}

impl LosingHub {
    fn losing(times: usize) -> Arc<Self> {
        let hub = Self::default();
        hub.losses_left.store(times, Ordering::SeqCst);
        Arc::new(hub)
    }

    /// Every request the daemon made of the hub for the session.
    fn requests(&self) -> usize {
        self.registrations.load(Ordering::SeqCst)
            + self.appends.load(Ordering::SeqCst)
            + self.lost_finalizes.load(Ordering::SeqCst)
            + self.finalizes.load(Ordering::SeqCst)
    }
}

/// A stand-in hub that keeps a session's records by their sequence number,
/// as a hub's high-water mark does, and answers the next
/// [`LosingHub::losses_left`] finalizes `404`, forgetting what it held, as a
/// hub whose database was reset does.
async fn start_losing_hub(hub: Arc<LosingHub>) -> String {
    let (registrations, appends, finalizes) = (hub.clone(), hub.clone(), hub);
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
                let hub = registrations.clone();
                async move {
                    hub.registrations.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                    )
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(move |headers: axum::http::HeaderMap| {
                let hub = appends.clone();
                async move {
                    hub.appends.fetch_add(1, Ordering::SeqCst);
                    let last = headers
                        .get("x-ah-last-event-seq")
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or_default();
                    let held = hub.held.fetch_max(last, Ordering::SeqCst).max(last);
                    axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                        acknowledged_seq: held,
                    })
                    .into_response()
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/finalize",
            post(move || {
                let hub = finalizes.clone();
                async move {
                    let lost = hub
                        .losses_left
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                            left.checked_sub(1)
                        })
                        .is_ok();
                    if lost {
                        hub.lost_finalizes.fetch_add(1, Ordering::SeqCst);
                        hub.lost_at.lock().unwrap().push(std::time::Instant::now());
                        hub.held.store(0, Ordering::SeqCst);
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    hub.finalizes.fetch_add(1, Ordering::SeqCst);
                    hub.sealed_holding.store(hub.held.load(Ordering::SeqCst), Ordering::SeqCst);
                    axum::Json(ah_rest_api_contract::RecordingFinalizeResponse {
                        finalized_at: "2026-11-03T06:08:39Z".to_string(),
                    })
                    .into_response()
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

/// The records of a session that ran and completed, and its outbox for the
/// hub: an ended session a previous daemon still owed the hub. Returns how
/// many records it holds.
fn write_ended_session(recordings: &Path, session_id: &str) -> u64 {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let started = chrono::Utc::now().timestamp_millis() as u64 - 60_000;
    let events = [
        SessionEvent::status(SessionStatus::Running, started),
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "line 0".to_string(),
            None,
            started + 1,
        ),
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "line 1".to_string(),
            None,
            started + 2,
        ),
        SessionEvent::status(SessionStatus::Completed, started + 3),
    ];
    for (i, event) in (0u32..).zip(&events) {
        registry.write_event(session_id, event, i).unwrap();
    }
    registry.finalize_session(session_id);
    let outbox = outbox_path(recordings, session_id, "hub");
    std::fs::create_dir_all(outbox.parent().unwrap()).unwrap();
    std::fs::write(
        &outbox,
        serde_json::to_vec(&ah_server::direct_upstream::OutboxState::default()).unwrap(),
    )
    .unwrap();
    events.len() as u64
}

/// A daemon starting over `recordings` with its upstream to the hub at `url`.
async fn upstream_to(recordings: &Path, url: &str) -> (DirectUpstream, ServerConnectionPool) {
    upstream_with(recordings, url, fast_config()).await
}

/// [`upstream_to`] with `config`.
async fn upstream_with(
    recordings: &Path,
    url: &str,
    config: DirectUpstreamConfig,
) -> (DirectUpstream, ServerConnectionPool) {
    let pool = pool_for(Some(url));
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    let upstream = DirectUpstream::start(
        pool.clone(),
        recordings.to_path_buf(),
        "device-a".to_string(),
        Arc::new(RecordedSessions {
            recordings: recordings.to_path_buf(),
        }),
        config,
    );
    (upstream, pool)
}

/// A hub that lost an ended session by the time it is asked to finalize its
/// recording (`404`) is sent the session again: registered, every record
/// appended again, and then finalized, so the hub's copy equals the local one
/// (AD-AREQ3; issue 2026-11-03-a-finalize-the-server-answers-404-is-retried-forever).
#[tokio::test(flavor = "current_thread")]
async fn a_session_the_server_lost_before_its_finalize_is_sent_again_and_finalized() {
    let log = TestLog::new("finalize-lost-once");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-lost-at-finalize";
    let records = write_ended_session(tmp.path(), session_id);
    let hub = LosingHub::losing(1);
    let url = start_losing_hub(hub.clone()).await;
    let (upstream, pool) = upstream_to(tmp.path(), &url).await;

    assert!(
        wait_until(Duration::from_secs(60), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|outbox| outbox.finalized)
        })
        .await,
        "the recording is finalized after the hub lost it: outbox {:?}, \
         {} registrations, {} appends, {} lost finalizes, {} finalizes",
        read_outbox(tmp.path(), session_id, "hub"),
        hub.registrations.load(Ordering::SeqCst),
        hub.appends.load(Ordering::SeqCst),
        hub.lost_finalizes.load(Ordering::SeqCst),
        hub.finalizes.load(Ordering::SeqCst),
    );
    assert_eq!(hub.lost_finalizes.load(Ordering::SeqCst), 1);
    assert_eq!(hub.finalizes.load(Ordering::SeqCst), 1);
    // At least: a reconnect of the pool (a probe that times out on a loaded
    // host) registers the session once more.
    assert!(
        hub.registrations.load(Ordering::SeqCst) >= 2,
        "the session is registered again after the hub lost it"
    );
    assert!(
        hub.appends.load(Ordering::SeqCst) >= 2,
        "the records are appended again"
    );
    assert_eq!(
        hub.sealed_holding.load(Ordering::SeqCst),
        records,
        "the hub holds every record when it seals the recording"
    );
    let outbox = read_outbox(tmp.path(), session_id, "hub").unwrap();
    assert_eq!(outbox.reregistrations, 1);
    assert_eq!(outbox.acked, records);
    assert_eq!(
        log.lines_with(&["upstream_session_reregistering", session_id]).len(),
        1,
        "the re-registration is logged once"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A hub that loses the session on finalize more often than the old bound of
/// three re-registrations, within the cutover window (FHA-M5), is sent it
/// again each time, and the recording is finalized once the hub keeps it.
#[tokio::test(flavor = "current_thread")]
async fn a_session_the_server_loses_often_inside_the_cutover_window_is_still_finalized() {
    let log = TestLog::new("finalize-lost-often");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-often-lost-at-finalize";
    let records = write_ended_session(tmp.path(), session_id);
    let losses = 5;
    let hub = LosingHub::losing(losses);
    let url = start_losing_hub(hub.clone()).await;
    let (upstream, pool) = upstream_to(tmp.path(), &url).await;

    assert!(
        wait_until(Duration::from_secs(60), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.finalized)
        })
        .await,
        "the recording is finalized: outbox {:?}, \
         {} registrations, {} appends, {} lost finalizes",
        read_outbox(tmp.path(), session_id, "hub"),
        hub.registrations.load(Ordering::SeqCst),
        hub.appends.load(Ordering::SeqCst),
        hub.lost_finalizes.load(Ordering::SeqCst),
    );
    assert_eq!(hub.lost_finalizes.load(Ordering::SeqCst), losses);
    assert_eq!(hub.finalizes.load(Ordering::SeqCst), 1);
    assert!(
        hub.registrations.load(Ordering::SeqCst) > losses,
        "the first registration and one after each loss"
    );
    assert_eq!(
        hub.sealed_holding.load(Ordering::SeqCst),
        records,
        "the hub holds every record when it seals the recording"
    );
    let outbox = read_outbox(tmp.path(), session_id, "hub").unwrap();
    assert_eq!(outbox.reregistrations, losses as u32);
    assert!(outbox.abandoned.is_none());
    assert!(upload_stopped(tmp.path(), session_id).is_none());
    assert!(log.lines_with(&["upstream_session_upload_stopped"]).is_empty());
    // A finalized recording owes the hub nothing more.
    let requests = hub.requests();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        hub.requests(),
        requests,
        "nothing is sent after the finalize"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// Each re-registration resends the whole recording, so the re-registrations
/// of a session the server keeps losing are spaced by their own backoff,
/// which doubles and then caps, apart from the ordinary retry backoff (here
/// much shorter); each is logged with the bytes it resends (observability-mgr,
/// FHA-M5).
#[tokio::test(flavor = "current_thread")]
async fn a_lost_sessions_reregistrations_back_off_doubling_up_to_a_cap() {
    let log = TestLog::new("reregistration-backoff");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-lost-backoff";
    write_ended_session(tmp.path(), session_id);
    let hub = LosingHub::losing(usize::MAX);
    let url = start_losing_hub(hub.clone()).await;
    let (start, cap) = (Duration::from_millis(300), Duration::from_millis(1200));
    let config = DirectUpstreamConfig {
        max_backoff: Duration::from_millis(50),
        reregistration_backoff: start,
        max_reregistration_backoff: cap,
        ..fast_config()
    };
    let (upstream, pool) = upstream_with(tmp.path(), &url, config).await;
    // Losses at t0, then about +300, +600, +1200, +1200, +1200 ms.
    assert!(
        wait_until(Duration::from_secs(30), || hub
            .lost_at
            .lock()
            .unwrap()
            .len()
            >= 6)
        .await,
        "the session is lost and registered again"
    );
    upstream.shutdown();
    pool.shutdown();
    let lost_at = hub.lost_at.lock().unwrap().clone();
    let gaps: Vec<Duration> = lost_at.windows(2).map(|w| w[1] - w[0]).take(5).collect();
    let expected = [start, start * 2, cap, cap, cap];
    for (gap, want) in gaps.iter().zip(expected) {
        assert!(
            *gap >= want && *gap < want + Duration::from_millis(700),
            "gaps between re-registrations {gaps:?}, expected about {expected:?}"
        );
    }
    let lines = log.lines_with(&["upstream_session_reregistering", session_id]);
    assert!(
        lines
            .iter()
            .all(|line| line.contains("bytes_resent=") && !line.contains("bytes_resent=0")),
        "each re-registration logs the bytes it resends: {lines:?}"
    );
}

/// The re-registration hold-off belongs to one outage: a session the server
/// loses again more than a cutover window after its last loss (a later
/// cutover, days later) starts again from the first wait, not from where the
/// earlier outage left it (hub-ha, FHA-M5).
#[tokio::test(flavor = "current_thread")]
async fn a_loss_more_than_a_window_after_the_last_starts_the_reregistration_backoff_again() {
    let log = TestLog::new("reregistration-backoff-reset");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-lost-twice";
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        tmp.path().to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let write = |records: std::ops::Range<u32>| {
        for i in records {
            let event = SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                format!("line {i}"),
                None,
                1_700_000_000_000 + u64::from(i),
            );
            registry.write_event(session_id, &event, i).expect("write an event");
        }
        registry.flush_session(session_id);
    };
    write(0..3);
    let hub = CutoverHub::refusing(StatusCode::NOT_FOUND);
    let url = start_cutover_hub(hub.clone()).await;
    let window = Duration::from_secs(1);
    let start = Duration::from_millis(300);
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        DirectUpstreamConfig {
            cutover_buffer: window,
            reregistration_backoff: start,
            max_reregistration_backoff: Duration::from_millis(2400),
            ..fast_config()
        },
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session_id);

    // The first outage: one loss, then the hub keeps the session.
    assert!(
        wait_until(Duration::from_secs(20), || hub
            .refused
            .load(Ordering::SeqCst)
            >= 1)
        .await
    );
    hub.refusing.store(0, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 3)
        })
        .await
    );
    // Longer than the window with no loss; then another outage.
    tokio::time::sleep(window + Duration::from_millis(500)).await;
    let refused = hub.refused.load(Ordering::SeqCst);
    hub.refusing.store(StatusCode::NOT_FOUND.as_u16(), Ordering::SeqCst);
    write(3..5);
    upstream.events_written(session_id);
    assert!(
        wait_until(Duration::from_secs(20), || hub
            .refused
            .load(Ordering::SeqCst)
            > refused)
        .await
    );
    hub.refusing.store(0, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 5)
        })
        .await,
        "the session is sent again after the second loss: log {}",
        log.path.display()
    );
    upstream.shutdown();
    pool.shutdown();

    let waits: Vec<String> = log
        .lines_with(&["upstream_session_reregistering", session_id])
        .iter()
        .filter_map(|line| {
            line.split_whitespace()
                .find_map(|field| field.strip_prefix("next_in_ms=").map(str::to_string))
        })
        .collect();
    assert!(
        waits.len() >= 2,
        "two losses, each re-registered: {waits:?}"
    );
    assert_eq!(
        waits.last().map(String::as_str),
        Some("300"),
        "the second outage starts from the first wait, not doubled: {waits:?}"
    );
}

/// A real hub: the REST server in this process, as `ah server start` builds
/// it (its store, its recordings directory and the AHR writer the recording
/// routes write through), with no task executor, since nothing here runs on
/// the hub. Stops serving when dropped.
struct RealHub {
    url: String,
    db: Arc<ah_local_db::Database>,
    task: tokio::task::JoinHandle<()>,
    background: Vec<tokio::task::AbortHandle>,
}

impl RealHub {
    async fn start(dir: &Path) -> Self {
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: dir.join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.join("recordings")),
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..ah_rest_server::config::AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        };
        let (state, background) =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("the hub's state")
                .into_state_with_abort_handles();
        let db = state.db.clone();
        let bound = Box::pin(ah_rest_server::Server::with_state(config, state))
            .await
            .expect("the hub")
            .bind()
            .await
            .expect("bind the hub");
        let url = format!("http://{}", bound.local_addr());
        let task = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        Self {
            url,
            db,
            task,
            background,
        }
    }

    /// The deletions the hub keeps for `origin` until it acknowledges them.
    async fn unacknowledged(&self, origin: &str) -> Vec<String> {
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let mut tx = self.db.begin_tenant_tx(&org).await.expect("tx");
        let pending =
            ah_local_db::DirectSessionDeletions::unacknowledged(tx.as_mut(), &org, origin)
                .await
                .expect("read the hub's unacknowledged deletions");
        tx.commit().await.expect("commit");
        pending
    }

    async fn delete(&self, session_id: &str) {
        let deleted = reqwest::Client::new()
            .delete(format!("{}/api/v1/sessions/{session_id}", self.url))
            .send()
            .await
            .expect("DELETE");
        assert!(
            deleted.status().is_success(),
            "DELETE {session_id}: {}",
            deleted.status()
        );
    }
}

impl Drop for RealHub {
    fn drop(&mut self) {
        self.task.abort();
        for handle in &self.background {
            handle.abort();
        }
    }
}

/// Sessions with one status that the daemon can delete: records each
/// deletion it is asked for, and fails the first deletion of each session
/// named in `fail_once`, as a daemon whose store is briefly unavailable does.
struct DeletingSessions {
    status: SessionStatus,
    deleted: Mutex<Vec<String>>,
    fail_once: Mutex<std::collections::HashSet<String>>,
}

impl DeletingSessions {
    fn new(status: SessionStatus) -> Self {
        Self {
            status,
            deleted: Mutex::new(Vec::new()),
            fail_once: Mutex::new(Default::default()),
        }
    }

    fn deleted(&self) -> Vec<String> {
        self.deleted.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LocalSessions for DeletingSessions {
    async fn describe(&self, _session_id: &str) -> Option<DirectSessionRegistration> {
        Some(DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(self.status.clone())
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
        session_id: &str,
        query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.files(session_id, query).await
    }
    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_metadata(session_id, path, query).await
    }
    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_content(session_id, path, query).await
    }
    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_diff(session_id, path, query).await
    }
    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        RunningSessions.subscribe_pty(session_id).await
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
    async fn delete_session(&self, session_id: &str) -> Result<(), String> {
        if self.fail_once.lock().unwrap().remove(session_id) {
            return Err("the store is briefly unavailable".to_string());
        }
        self.deleted.lock().unwrap().push(session_id.to_string());
        Ok(())
    }
}

/// NI-M7 item 6 (`specs/Session-Activity-States.md` § How an execution
/// ends, decision 6; `specs/REST-Service/API.md` `GET /api/v1/daemon-channel`,
/// `sessionDeleted`): a session whose upload ended, deleted on a real hub,
/// is deleted on its origin through the reverse stream, and the origin's
/// answer acknowledges it, so the hub forgets it. A deletion the hub recorded
/// for a session this daemon never sent it is acknowledged without deleting
/// anything: the hub may delete only what it was given.
#[tokio::test(flavor = "current_thread")]
async fn test_ni_m7_6_a_hub_deletion_reaches_the_origin_over_the_reverse_stream() {
    let log = TestLog::new("ni-m7-6-reverse-stream");
    let daemon_dir = tempfile::tempdir().unwrap();
    let hub_dir = tempfile::tempdir().unwrap();
    let hub = RealHub::start(hub_dir.path()).await;
    let session = "s-ended-then-deleted";
    {
        // A deletion of a session this daemon never held, recorded while the
        // daemon was away.
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let mut tx = hub.db.begin_tenant_tx(&org).await.unwrap();
        ah_local_db::DirectSessionDeletions::record(tx.as_mut(), &org, "s-never-here", "device-a")
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    write_events(daemon_dir.path(), session, 3);
    let pool = pool_for(Some(&hub.url));
    let sessions = Arc::new(DeletingSessions::new(SessionStatus::Completed));
    let upstream = DirectUpstream::start(
        pool.clone(),
        daemon_dir.path().to_path_buf(),
        "device-a".to_string(),
        sessions.clone(),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session);
    upstream.session_disconnected(session);
    let finished = wait_until(Duration::from_secs(20), || {
        read_outbox(daemon_dir.path(), session, "hub").is_some_and(|outbox| outbox.finalized)
    })
    .await;
    assert!(finished, "premise: the upload ended\n{}", log.contents());
    let never_here_settled = async {
        for _ in 0..200 {
            if hub.unacknowledged("device-a").await.is_empty() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
    .await;
    assert!(
        never_here_settled,
        "a deletion of a session the daemon never held is acknowledged on its stream: {:?}\n{}",
        hub.unacknowledged("device-a").await,
        log.contents()
    );

    hub.delete(session).await;
    let deleted = wait_until(Duration::from_secs(10), || {
        sessions.deleted().contains(&session.to_string())
    })
    .await;
    assert!(
        deleted,
        "the origin deletes its copy: {:?}\n{}",
        sessions.deleted(),
        log.contents()
    );
    let mut acknowledged = false;
    for _ in 0..200 {
        if hub.unacknowledged("device-a").await.is_empty() {
            acknowledged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        acknowledged,
        "the hub forgets an acknowledged deletion: {:?}\n{}",
        hub.unacknowledged("device-a").await,
        log.contents()
    );
    assert_eq!(
        sessions.deleted(),
        vec![session.to_string()],
        "only the session sent to that hub is deleted here"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// NI-M7 item 6: a deletion the origin fails to apply is not acknowledged,
/// and the hub sends it again on the origin's next stream (here, after the
/// daemon restarts), where it is applied and acknowledged.
#[tokio::test(flavor = "current_thread")]
async fn test_ni_m7_6_a_deletion_the_origin_failed_is_sent_on_its_next_stream() {
    let log = TestLog::new("ni-m7-6-retry");
    let daemon_dir = tempfile::tempdir().unwrap();
    let hub_dir = tempfile::tempdir().unwrap();
    let hub = RealHub::start(hub_dir.path()).await;
    let session = "s-delete-fails-once";
    write_events(daemon_dir.path(), session, 2);
    let pool = pool_for(Some(&hub.url));
    let sessions = Arc::new(DeletingSessions::new(SessionStatus::Completed));
    sessions.fail_once.lock().unwrap().insert(session.to_string());
    let start = || {
        DirectUpstream::start(
            pool.clone(),
            daemon_dir.path().to_path_buf(),
            "device-a".to_string(),
            sessions.clone(),
            fast_config(),
        )
    };
    let upstream = start();
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session);
    upstream.session_disconnected(session);
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(daemon_dir.path(), session, "hub").is_some_and(|outbox| outbox.finalized)
        })
        .await,
        "premise: the upload ended\n{}",
        log.contents()
    );

    hub.delete(session).await;
    // The failed attempt leaves the deletion with the hub.
    assert!(
        wait_until(Duration::from_secs(10), || sessions
            .fail_once
            .lock()
            .unwrap()
            .is_empty())
        .await,
        "premise: the daemon was asked\n{}",
        log.contents()
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        hub.unacknowledged("device-a").await,
        vec![session.to_string()],
        "a failed deletion is not acknowledged\n{}",
        log.contents()
    );
    assert!(sessions.deleted().is_empty());

    upstream.shutdown();
    let upstream = start();
    let deleted = wait_until(Duration::from_secs(20), || {
        sessions.deleted().contains(&session.to_string())
    })
    .await;
    assert!(
        deleted,
        "the next stream carries it again\n{}",
        log.contents()
    );
    let mut acknowledged = false;
    for _ in 0..200 {
        if hub.unacknowledged("device-a").await.is_empty() {
            acknowledged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(acknowledged, "then acknowledged\n{}", log.contents());
    upstream.shutdown();
    pool.shutdown();
}

/// NI-M7 item 6: a session this machine no longer holds (its recording
/// carries the deletion marker a local deletion leaves) is not uploaded to
/// any server again: the origin does not forward a deletion, it stops
/// uploading (decision 6).
#[tokio::test(flavor = "current_thread")]
async fn test_ni_m7_6_a_session_deleted_here_is_not_uploaded_anywhere() {
    let log = TestLog::new("ni-m7-6-not-uploaded");
    let daemon_dir = tempfile::tempdir().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let url = start_recording_server(bodies.clone()).await;
    let session = "s-deleted-here";
    write_events(daemon_dir.path(), session, 2);
    std::fs::write(
        daemon_dir.path().join(session).join("deleted.json"),
        r#"{"deleted_at":"2026-11-14T00:00:00Z","reason":null}"#,
    )
    .unwrap();
    let pool = pool_for(Some(&url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        daemon_dir.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session);
    let settled = wait_until(Duration::from_secs(10), || {
        read_outbox(daemon_dir.path(), session, "hub").is_some_and(|o| o.abandoned.is_some())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let registrations = bodies.lock().unwrap().len();
    assert_eq!(
        registrations,
        0,
        "a deleted session is not registered\n{}",
        log.contents()
    );
    assert!(
        settled,
        "its upload is settled, saying why: {:?}\n{}",
        read_outbox(daemon_dir.path(), session, "hub"),
        log.contents()
    );
    upstream.shutdown();
    pool.shutdown();
}

/// NI-M7 item 6: a bare `410` (one without the `session_deleted` code, as a
/// proxy or a server that is not an Agent Harbor one may answer) ends the
/// upload as a refusal and deletes nothing on this machine: only the hub's
/// own deletion answer may delete the origin's copy.
#[tokio::test(flavor = "current_thread")]
async fn test_ni_m7_6_a_bare_410_deletes_nothing_here() {
    let log = TestLog::new("ni-m7-6-bare-410");
    let tmp = tempfile::tempdir().unwrap();
    let counts = Arc::new(Counts::default());
    let url = start_server(StatusCode::GONE, counts.clone()).await;
    let pool = pool_for(Some(&url));
    let sessions = Arc::new(DeletingSessions::new(SessionStatus::Running));
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        sessions.clone(),
        DirectUpstreamConfig {
            reverse_stream: false,
            ..fast_config()
        },
    );
    write_events(tmp.path(), "s-bare-410", 2);
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started("s-bare-410");
    // A refusal stops the upload with the upload-stopped marker (FHA-M5).
    let settled = wait_until(Duration::from_secs(20), || {
        upload_stopped(tmp.path(), "s-bare-410").is_some()
    })
    .await;
    assert!(
        settled,
        "premise: the append was answered 410 and the upload ended\n{}",
        log.contents()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        sessions.deleted().is_empty(),
        "a bare 410 deletes nothing here: {:?}\n{}",
        sessions.deleted(),
        log.contents()
    );
    upstream.shutdown();
    pool.shutdown();
}

/// Whether the hub's store holds a row for `session_id`.
async fn hub_row_exists(db: &ah_local_db::Database, session_id: &str) -> bool {
    ah_local_db::SessionStore::for_database(db, &ah_local_db::TenantContext::default())
        .get(session_id)
        .await
        .expect("read the hub's store")
        .is_some()
}

/// NI-OD6 B2 (`specs/Session-Activity-States.md` § Abandoning a session is
/// deleting it): a direct session deleted on the hub stays deleted. Against a
/// **real** hub (the REST server in this process, with its store and
/// recordings directory) and the daemon's real upstream code: the daemon
/// registers the session and uploads its recording, the hub deletes it, and
/// the daemon's next append (its recording grew) is answered `410 Gone`
/// (`session_deleted`). The daemon stops replicating that session for good —
/// it does not register it again, which before the fix recreated the row and
/// brought the session back — and the hub keeps it out of the session list
/// and detail. The hub answers a registration, an append and a finalize of
/// the deleted id the same way, creating nothing.
#[tokio::test(flavor = "current_thread")]
async fn a_session_deleted_on_the_hub_is_not_replicated_again() {
    let log = TestLog::new("deleted-on-the-hub");
    let daemon_dir = tempfile::tempdir().unwrap();
    let hub_dir = tempfile::tempdir().unwrap();
    let real_hub = RealHub::start(hub_dir.path()).await;
    let hub = real_hub.url.clone();
    let db = real_hub.db.clone();
    let http = reqwest::Client::new();
    let session = "s-deleted-on-hub";

    write_events(daemon_dir.path(), session, 3);
    let pool = pool_for(Some(&hub));
    // The reverse stream is off, so the hub can reach the daemon only by its
    // `410`: what the daemon deletes here, it learnt from that answer.
    let sessions = Arc::new(DeletingSessions::new(SessionStatus::Running));
    let upstream = DirectUpstream::start(
        pool.clone(),
        daemon_dir.path().to_path_buf(),
        "device-a".to_string(),
        sessions.clone(),
        DirectUpstreamConfig {
            reverse_stream: false,
            ..fast_config()
        },
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session);
    let uploaded = wait_until(Duration::from_secs(20), || {
        read_outbox(daemon_dir.path(), session, "hub").is_some_and(|outbox| outbox.acked >= 3)
    })
    .await;
    assert!(
        uploaded,
        "premise: the session reached the hub\n{}",
        log.contents()
    );
    assert!(
        hub_row_exists(&db, session).await,
        "premise: the hub holds it"
    );

    let deleted = http
        .delete(format!("{hub}/api/v1/sessions/{session}"))
        .json(&serde_json::json!({"reason": "abandoned"}))
        .send()
        .await
        .expect("DELETE");
    assert!(
        deleted.status().is_success(),
        "DELETE: {}",
        deleted.status()
    );

    // The session goes on recording on its machine: the daemon owes the hub
    // the new records.
    write_events(daemon_dir.path(), session, 2);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut came_back = false;
    loop {
        if hub_row_exists(&db, session).await {
            came_back = true;
            break;
        }
        if read_outbox(daemon_dir.path(), session, "hub").is_some_and(|o| o.abandoned.is_some()) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the daemon neither stopped nor re-registered\n{}",
            log.contents()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Long enough for several more passes of a daemon that kept going.
    tokio::time::sleep(Duration::from_millis(800)).await;
    came_back |= hub_row_exists(&db, session).await;
    let outbox = read_outbox(daemon_dir.path(), session, "hub").expect("the outbox");
    let detail = http.get(format!("{hub}/api/v1/sessions/{session}")).send().await.unwrap();
    let listed: serde_json::Value = http
        .get(format!("{hub}/api/v1/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let report = format!(
        "came back: {came_back}\noutbox: {outbox:?}\ndetail: {}\nlist: {listed}\nlog:\n{}",
        detail.status(),
        log.contents()
    );
    assert!(
        !came_back,
        "the deleted session was registered again: {report}"
    );
    assert!(
        outbox.abandoned.as_deref().is_some_and(|reason| reason.contains("deleted")),
        "the daemon stopped replicating it, saying why: {report}"
    );
    // NI-M7 item 6: and it deleted its own copy.
    assert_eq!(
        sessions.deleted(),
        vec![session.to_string()],
        "the 410 deletes the origin's copy: {report}"
    );
    assert_eq!(detail.status(), reqwest::StatusCode::NOT_FOUND, "{report}");
    assert!(!listed.to_string().contains(session), "{report}");

    // The hub's three writes of a deleted id answer the same, and create
    // nothing.
    let register = http
        .put(format!("{hub}/api/v1/sessions/{session}/direct"))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            "device-a",
        )
        .json(&DirectSessionRegistration::bare(SessionStatus::Running))
        .send()
        .await
        .unwrap();
    let append = http
        .post(format!("{hub}/api/v1/sessions/{session}/recording/append"))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            "device-a",
        )
        .json(&serde_json::json!({"frames": [], "last_event_seq": 9}))
        .send()
        .await
        .unwrap();
    let finalize = http
        .post(format!(
            "{hub}/api/v1/sessions/{session}/recording/finalize"
        ))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            "device-a",
        )
        .json(&serde_json::json!({"final_event_seq": 5}))
        .send()
        .await
        .unwrap();
    let mut answers = Vec::new();
    for (what, response) in [
        ("register", register),
        ("append", append),
        ("finalize", finalize),
    ] {
        let status = response.status();
        let body: serde_json::Value = response.json().await.unwrap_or_default();
        answers.push((what, status, body));
    }
    let report = format!("{answers:#?}");
    for (_, status, body) in &answers {
        assert_eq!(*status, reqwest::StatusCode::GONE, "{report}");
        assert_eq!(body["code"], "session_deleted", "{report}");
    }
    assert!(!hub_row_exists(&db, session).await, "{report}");
    upstream.shutdown();
    pool.shutdown();
}

/// Running sessions that record every Manager decision a server relays to
/// them, and answer it delivered.
#[derive(Default)]
struct DecidingSessions {
    decisions: Mutex<Vec<(String, ah_rest_api_contract::ManagerDecisionDelivery)>>,
}

impl DecidingSessions {
    fn decisions(&self) -> Vec<(String, ah_rest_api_contract::ManagerDecisionDelivery)> {
        self.decisions.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LocalSessions for DecidingSessions {
    async fn describe(&self, session_id: &str) -> Option<DirectSessionRegistration> {
        RunningSessions.describe(session_id).await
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
        session_id: &str,
        query: &ah_rest_api_contract::ListSessionFilesQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.files(session_id, query).await
    }
    async fn file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_metadata(session_id, path, query).await
    }
    async fn file_content(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_content(session_id, path, query).await
    }
    async fn file_diff(
        &self,
        session_id: &str,
        path: &str,
        query: &ah_rest_api_contract::SessionFileDiffQuery,
    ) -> DaemonDiffAnswer {
        RunningSessions.file_diff(session_id, path, query).await
    }
    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> Result<
        (
            Vec<TaskManagerMessage>,
            tokio::sync::broadcast::Receiver<TaskManagerMessage>,
        ),
        String,
    > {
        RunningSessions.subscribe_pty(session_id).await
    }
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) {}
    async fn inject_resize(&self, _session_id: &str, _cols: u16, _rows: u16) {}
    async fn manager_decision(
        &self,
        session_id: &str,
        request: ah_rest_api_contract::ManagerDecisionDelivery,
    ) -> DaemonDiffAnswer {
        let answer = serde_json::json!({
            "sessionId": session_id,
            "itemId": request.item_id,
            "operationId": request.operation_id,
            "outcome": "delivered",
        });
        self.decisions.lock().unwrap().push((session_id.to_string(), request));
        DaemonDiffAnswer {
            status: 200,
            body: answer,
        }
    }
}

/// `POST /api/v1/sessions/{session_id}/manager-decision` on `hub` with an
/// answer to `item`, as a scheduler holding `claimant`'s claim sends it.
async fn post_decision(hub: &str, session_id: &str, item: &str) -> (u16, serde_json::Value) {
    let response = reqwest::Client::new()
        .post(format!(
            "{hub}/api/v1/sessions/{session_id}/manager-decision"
        ))
        .json(&serde_json::json!({
            "itemId": item,
            "requestId": "toolu_01Relayed",
            "kind": "blocked_question",
            "action": {"action": "answer_blocking_question", "answer": "JWT (Recommended)"},
            "claimant": "evaluation-scheduler:elsewhere",
        }))
        .send()
        .await
        .expect("POST manager-decision");
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or_default())
}

/// FM25 S3 (`specs/REST-Service/API.md` § Deliver a Manager decision, "A
/// direct session"; daemon-channel kind `managerDecision`): a Manager
/// decision a real hub is sent for a direct session goes down the origin's
/// reverse stream, and the origin answers it, for a session it sends that
/// hub: the decision reaches its local sessions as sent (the claimant
/// relayed, an operation id the hub drew), and the origin's answer is
/// relayed unchanged. A decision for a session the hub lists under this
/// origin but the origin never sent there is answered `404
/// session_not_found` and reaches nothing: a server may write only to what
/// it was given.
#[tokio::test(flavor = "current_thread")]
async fn a_manager_decision_down_the_reverse_stream_is_delivered_only_for_a_session_sent_there() {
    let log = TestLog::new("fm25-manager-decision-relay");
    let daemon_dir = tempfile::tempdir().unwrap();
    let hub_dir = tempfile::tempdir().unwrap();
    let hub = RealHub::start(hub_dir.path()).await;
    let sent = "s-fm25-sent-there";
    let not_sent = "s-fm25-never-sent";
    write_events(daemon_dir.path(), sent, 2);
    let pool = pool_for(Some(&hub.url));
    let sessions = Arc::new(DecidingSessions::default());
    let upstream = DirectUpstream::start(
        pool.clone(),
        daemon_dir.path().to_path_buf(),
        "device-a".to_string(),
        sessions.clone(),
        fast_config(),
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(sent);
    let mut registered = false;
    for _ in 0..200 {
        let status = reqwest::get(format!("{}/api/v1/sessions/{sent}", hub.url))
            .await
            .map(|response| response.status())
            .ok();
        if status == Some(reqwest::StatusCode::OK)
            && outbox_path(daemon_dir.path(), sent, "hub").is_file()
        {
            registered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        registered,
        "premise: the hub holds the direct session\n{}",
        log.contents()
    );
    // The hub lists a second session under this origin, which this daemon
    // never sent it.
    let listed = reqwest::Client::new()
        .put(format!("{}/api/v1/sessions/{not_sent}/direct", hub.url))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            "device-a",
        )
        .json(&DirectSessionRegistration {
            agent: Some("codex".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        })
        .send()
        .await
        .expect("PUT direct");
    assert!(listed.status().is_success(), "premise: {}", listed.status());

    let item = format!("{sent}@1700000000000");
    let mut relayed = None;
    for _ in 0..100 {
        let (status, body) = post_decision(&hub.url, sent, &item).await;
        // Until the reverse stream is open the hub answers 503
        // origin_unreachable and sends nothing.
        if status != 503 {
            relayed = Some((status, body));
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, body) = relayed.expect("the hub reaches the origin");
    assert_eq!(
        status,
        200,
        "the origin's answer is relayed: {body}\n{}",
        log.contents()
    );
    assert_eq!(body["outcome"], "delivered", "{body}");
    let decisions = sessions.decisions();
    assert_eq!(decisions.len(), 1, "{decisions:?}\n{}", log.contents());
    let (session_id, decision) = &decisions[0];
    assert_eq!(session_id, sent);
    assert_eq!(decision.item_id, item);
    assert_eq!(decision.claimant, "evaluation-scheduler:elsewhere");
    assert_eq!(decision.request_id.as_deref(), Some("toolu_01Relayed"));
    assert_eq!(decision.action.answer.as_deref(), Some("JWT (Recommended)"));
    let operation_id = decision.operation_id.clone().expect("the hub names the delivery");
    assert_eq!(body["operationId"], operation_id.as_str(), "{body}");

    let (status, body) =
        post_decision(&hub.url, not_sent, &format!("{not_sent}@1700000000000")).await;
    assert_eq!(status, 404, "{body}\n{}", log.contents());
    assert_eq!(body["code"], "session_not_found", "{body}");
    assert_eq!(
        sessions.decisions().len(),
        1,
        "nothing reaches a session this machine did not send that hub"
    );
    upstream.shutdown();
    pool.shutdown();
}

// ---------------------------------------------------------------------------
// FM25 S3b: the claim of a direct session's item is taken at its origin.
// ---------------------------------------------------------------------------

/// How long a positive check of the claim relay waits for what is due.
const RELAY_DUE: Duration = Duration::from_secs(20);

/// How long a negative check of the claim relay waits for what must not come.
const RELAY_QUIET: Duration = Duration::from_millis(1500);

/// The origin's device id in the claim relay tests.
const ORIGIN_DEVICE: &str = "device-b";

/// The question the origin's session waits on, and the tool use it parked on.
const RELAY_QUESTION: &str = "Which authentication method should I implement?";
const RELAY_PARKED_ON: &str = "toolu_01RelayQuestion";

/// A real REST server over its own database, built as the daemon and the hub
/// build theirs (the production dependencies, without a task executor), whose
/// state the test keeps: the hub, or the origin daemon's REST state, which
/// `AppStateLocalSessions` answers the hub's reverse stream from. Its
/// recorder is a `TestTaskController`, which records what a live session
/// receives instead of running an agent.
struct StateServer {
    url: String,
    /// Boxed: the state is large, and the test body's future stays small.
    state: Box<ah_rest_server::state::AppState>,
    claims: ah_rest_server::inbox_claims::InboxClaims,
    controller: Arc<ah_rest_server::test_harness::test_controller::TestTaskController>,
    task: tokio::task::JoinHandle<()>,
    background: Vec<tokio::task::AbortHandle>,
}

impl StateServer {
    /// A server over `dir`, running by `clock`; it keeps recordings (as a hub
    /// keeps the uploads it is sent) when `recordings`, and its evaluation
    /// scheduler decides with `manager` when given.
    fn start(
        dir: PathBuf,
        clock: Arc<ah_rest_server::cache_warmth::ManualWarmthClock>,
        recordings: bool,
        manager: Option<ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Self> + Send>> {
        Box::pin(async move {
            std::fs::create_dir_all(&dir).expect("server dir");
            let claims = ah_rest_server::inbox_claims::InboxClaims::default();
            let config = ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                database_path: dir.join("server.sqlite").to_string_lossy().to_string(),
                recordings_dir: recordings.then(|| dir.join("recordings")),
                inbox_claims: claims.clone(),
                acp: ah_rest_server::config::AcpConfig {
                    enabled: false,
                    bind_addr: "127.0.0.1:0".parse().unwrap(),
                    ..ah_rest_server::config::AcpConfig::default()
                },
                ..ah_rest_server::ServerConfig::default()
            };
            if let Some(setup) = manager {
                config.manager_evaluation.install(setup);
            }
            let (mut state, background) =
                ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(
                    config.clone(),
                )
                .await
                .expect("the server's state")
                .into_state_with_abort_handles();
            let controller =
                Arc::new(ah_rest_server::test_harness::test_controller::TestTaskController::new());
            state.task_controller = Some(controller.clone());
            state.cache_warmth.use_clock(clock);
            let kept = Box::new(state.clone());
            let bound = Box::pin(ah_rest_server::Server::with_state(config, state))
                .await
                .expect("the server")
                .bind()
                .await
                .expect("bind the server");
            let url = format!("http://{}", bound.local_addr());
            let task = tokio::spawn(async move {
                let _ = bound.serve().await;
            });
            Self {
                url,
                state: kept,
                claims,
                controller,
                task,
                background,
            }
        })
    }

    /// The live claim this server holds on `item` now, by claimant.
    fn holder(&self, item: &str) -> Option<String> {
        let now = u64::try_from(self.state.cache_warmth.clock().now().timestamp_millis())
            .unwrap_or_default();
        self.claims.holder(item, now).map(|claim| claim.claimant)
    }

    /// The ids this server's inbox lists.
    async fn inbox_ids(&self) -> Vec<String> {
        let Ok(response) = reqwest::get(format!("{}/api/v1/inbox", self.url)).await else {
            return Vec::new();
        };
        let inbox: serde_json::Value = response.json().await.unwrap_or_default();
        inbox["items"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `POST /api/v1/inbox/items/{item}/claim` here as `claimant`.
    async fn claim(&self, item: &str, claimant: &str) -> (u16, serde_json::Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/inbox/items/{item}/claim", self.url))
            .json(&serde_json::json!({ "claimant": claimant }))
            .send()
            .await
            .expect("POST claim");
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or_default())
    }

    /// `DELETE /api/v1/inbox/items/{item}/claim?claimant=` here.
    async fn release(&self, item: &str, claimant: &str) -> (u16, serde_json::Value) {
        let response = reqwest::Client::new()
            .delete(format!("{}/api/v1/inbox/items/{item}/claim", self.url))
            .query(&[("claimant", claimant)])
            .send()
            .await
            .expect("DELETE claim");
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or_default())
    }

    /// Whether the origin's reverse stream to this server is live.
    fn origin_connected(&self) -> bool {
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        self.state.daemon_channels.is_connected(&org, ORIGIN_DEVICE)
    }
}

impl Drop for StateServer {
    fn drop(&mut self) {
        self.task.abort();
        for handle in &self.background {
            handle.abort();
        }
    }
}

/// Write `events` of `session_id` into the AHR recording under `recordings`
/// that the origin's direct upstream uploads, as its recorder writes them.
fn record_events(recordings: &Path, session_id: &str, events: &[SessionEvent]) {
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    for (seq, event) in events.iter().enumerate() {
        registry
            .write_event(session_id, event, u32::try_from(seq).unwrap())
            .expect("record an event");
    }
    registry.flush_session(session_id);
}

/// A running session in `origin`'s store that consents to answered questions
/// (`--auto-answer questions`), parked at `at_ms` on [`RELAY_QUESTION`], its
/// events also recorded under `recordings` for the direct upstream to send.
/// Returns the session and its item's id.
async fn waiting_direct_session(
    origin: &StateServer,
    recordings: &Path,
    at_ms: u64,
) -> (String, String) {
    let mut request =
        ah_rest_server::test_harness::rest_harness::RestHarness::sample_task_request();
    request.manager = Some(ah_rest_api_contract::ManagerRequest {
        auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
        ..ah_rest_api_contract::ManagerRequest::default()
    });
    let store = &origin.state.session_store;
    let session_id = store
        .create_session(&request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    let mut stored = store.get_session(&session_id).await.expect("read").expect("session");
    stored.session.status = SessionStatus::Running;
    store.update_session(&session_id, &stored).await.expect("running");
    let events = [
        SessionEvent::thought(
            "I read auth.rs: sessions use cookies today".to_string(),
            None,
            at_ms - 1_000,
        ),
        SessionEvent::agent_question(
            RELAY_PARKED_ON,
            ah_rest_api_contract::SessionAgentQuestionKind::SingleChoice,
            RELAY_QUESTION,
            &[],
            at_ms,
        ),
        SessionEvent::session_awaiting_input(RELAY_PARKED_ON, at_ms),
    ];
    for event in &events {
        store.add_session_event(&session_id, event.clone()).await.expect("event");
    }
    record_events(recordings, &session_id, &events);
    (session_id.clone(), format!("{session_id}@{at_ms}"))
}

/// A hub, a daemon B (the origin) holding a waiting direct session it
/// registers with the hub and uploads to it, and B's reverse stream to the
/// hub, live.
struct ClaimRelay {
    _dir: tempfile::TempDir,
    clock: Arc<ah_rest_server::cache_warmth::ManualWarmthClock>,
    now: chrono::DateTime<chrono::Utc>,
    hub: StateServer,
    origin: StateServer,
    /// B's recordings, which its direct upstream sends.
    recordings: PathBuf,
    session: String,
    item: String,
    pool: ServerConnectionPool,
    upstream: DirectUpstream,
}

impl ClaimRelay {
    /// The fleet, the hub's scheduler deciding with `hub_manager` when given.
    fn start(
        hub_manager: Option<ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Self> + Send>> {
        Box::pin(async move {
            let dir = tempfile::tempdir().unwrap();
            let now =
                chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).expect("now");
            let clock = Arc::new(ah_rest_server::cache_warmth::ManualWarmthClock::new(now));
            let hub =
                StateServer::start(dir.path().join("hub"), clock.clone(), true, hub_manager).await;
            let origin =
                StateServer::start(dir.path().join("origin"), clock.clone(), false, None).await;
            let recordings = dir.path().join("origin-recordings");
            let at_ms = u64::try_from(now.timestamp_millis()).unwrap();
            let (session, item) = waiting_direct_session(&origin, &recordings, at_ms).await;
            let pool = pool_for(Some(&hub.url));
            let upstream = DirectUpstream::start(
                pool.clone(),
                recordings.clone(),
                ORIGIN_DEVICE.to_string(),
                Arc::new(ah_server::direct_upstream::AppStateLocalSessions::new(
                    (*origin.state).clone(),
                )),
                fast_config(),
            );
            assert!(wait_until(RELAY_DUE, || !pool.status().is_empty()).await);
            upstream.session_started(&session);
            let fleet = Self {
                _dir: dir,
                clock,
                now,
                hub,
                origin,
                recordings,
                session,
                item,
                pool,
                upstream,
            };
            fleet.listed_on_the_hub(&fleet.item.clone()).await;
            fleet
        })
    }

    /// Wait until the hub lists `item`, uploaded by the origin, and holds
    /// the origin's reverse stream.
    async fn listed_on_the_hub(&self, item: &str) {
        let until = tokio::time::Instant::now() + RELAY_DUE;
        loop {
            let ids = self.hub.inbox_ids().await;
            if ids.iter().any(|id| id == item) && self.hub.origin_connected() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < until,
                "premise: the hub lists the origin's item {item} (it lists {ids:?}) and holds \
                 its reverse stream ({})",
                self.hub.origin_connected()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn at(&self, after: chrono::Duration) {
        self.clock.set(self.now + after);
    }
}

/// FM25 S3b (`specs/REST-Service/API.md` § Claim an inbox item, the relay to
/// a direct session's origin; daemon-channel kinds `claimItem` and
/// `releaseClaim`). A claim on a direct session's item posted to the hub is
/// taken at the session's origin, in the origin's own claims, and the
/// origin's answer is relayed unchanged: `200` with the origin's lease, a
/// second claimant's `409` naming the holder, a renewal's later
/// `expiresAt`. A release is relayed too, and releases only the named
/// claimant's claim. The hub keeps no claim of its own for the item. While
/// the origin's reverse stream is down, a claim, a renewal and a release are
/// answered `503 origin_unreachable`, and nothing changes at the origin.
///
/// @spec specs/REST-Service/API.md#claim-an-inbox-item
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hub_claims_a_direct_sessions_item_at_its_origin() {
    let relay = ClaimRelay::start(None).await;
    let item = relay.item.clone();
    let (one, two) = ("evaluation-scheduler:one", "evaluation-scheduler:two");

    let (status, first) = relay.hub.claim(&item, one).await;
    assert_eq!(status, 200, "the origin's claim is relayed: {first}");
    assert_eq!(first["claimant"], one, "{first}");
    assert_eq!(
        relay.origin.holder(&item).as_deref(),
        Some(one),
        "the claim is taken in the origin's own claims"
    );
    assert_eq!(
        relay.hub.holder(&item),
        None,
        "the hub keeps no claim of its own"
    );

    let (status, held) = relay.hub.claim(&item, two).await;
    assert_eq!(
        status, 409,
        "another claimant gets the origin's answer: {held}"
    );
    assert_eq!(
        held["claimant"], one,
        "the origin's holder is named: {held}"
    );
    assert_eq!(relay.hub.holder(&item), None);

    relay.at(chrono::Duration::minutes(1));
    let (status, renewed) = relay.hub.claim(&item, one).await;
    assert_eq!(status, 200, "the renewal is relayed: {renewed}");
    let lapse = |body: &serde_json::Value| {
        chrono::DateTime::parse_from_rfc3339(body["expiresAt"].as_str().expect("expiresAt"))
            .expect("an RFC 3339 expiresAt")
    };
    assert!(
        lapse(&renewed) > lapse(&first),
        "the renewal moves the origin's lease: {first} then {renewed}"
    );

    let (status, _) = relay.hub.release(&item, two).await;
    assert_eq!(status, 204);
    assert_eq!(
        relay.origin.holder(&item).as_deref(),
        Some(one),
        "a release names its claimant: another's claim stays"
    );
    let (status, _) = relay.hub.release(&item, one).await;
    assert_eq!(status, 204);
    assert_eq!(
        relay.origin.holder(&item),
        None,
        "the release reaches the origin"
    );

    let (status, body) = relay.hub.claim(&item, one).await;
    assert_eq!(status, 200, "{body}");
    relay.upstream.shutdown();
    relay.pool.shutdown();
    assert!(
        wait_until(RELAY_DUE, || !relay.hub.origin_connected()).await,
        "premise: the origin's reverse stream ends"
    );
    for (status, body) in [
        relay.hub.claim(&item, one).await,
        relay.hub.claim(&item, two).await,
        relay.hub.release(&item, one).await,
    ] {
        assert_eq!(
            (status, body["code"].as_str()),
            (503, Some("origin_unreachable")),
            "{body}"
        );
    }
    assert_eq!(
        relay.origin.holder(&item).as_deref(),
        Some(one),
        "nothing is claimed or released at the origin while it cannot be reached"
    );
    assert_eq!(relay.hub.holder(&item), None, "and nothing on the hub");
}

/// How long the inbox stream takes to send a claim's change when it is woken:
/// well within its `SAFETY_INTERVAL` (30 s), after which it would re-read
/// without being woken.
const STREAM_WOKEN: Duration = Duration::from_secs(10);

/// An open `GET /api/v1/inbox/events` stream, read frame by frame.
struct InboxStream {
    response: reqwest::Response,
    buffer: String,
}

impl InboxStream {
    /// The stream of the server at `url`, past its first frame (`resync`).
    async fn open(url: &str) -> Self {
        let response = reqwest::get(format!("{url}/api/v1/inbox/events"))
            .await
            .expect("GET /api/v1/inbox/events");
        assert!(response.status().is_success(), "{}", response.status());
        let mut stream = Self {
            response,
            buffer: String::new(),
        };
        let (event, data) = stream.frame().await;
        assert_eq!(event, "resync", "the stream starts with a resync: {data}");
        stream
    }

    /// The next frame with an `event`, as its event and its `data`.
    async fn frame(&mut self) -> (String, serde_json::Value) {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let mut event = String::new();
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(value) = line.strip_prefix("event:") {
                        event = value.trim().to_string();
                    } else if let Some(value) = line.strip_prefix("data:") {
                        data.push_str(value.trim());
                    }
                }
                if !event.is_empty() {
                    return (event, serde_json::from_str(&data).expect("a JSON frame"));
                }
                continue;
            }
            let chunk = self.response.chunk().await.expect("bytes").expect("the stream stays open");
            self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        }
    }

    /// The first `changed` frame naming a change of `item`'s claim within
    /// `limit`, or `None`.
    async fn claim_change(&mut self, item: &str, limit: Duration) -> Option<serde_json::Value> {
        tokio::time::timeout(limit, async {
            loop {
                let (event, data) = self.frame().await;
                let names_item = data["claims"]
                    .as_array()
                    .is_some_and(|claims| claims.iter().any(|claimed| claimed == item));
                if event == "changed" && names_item {
                    return data;
                }
            }
        })
        .await
        .ok()
    }
}

/// FM25 S3b with Hub Hot-Path Performance HHP-M3 (`specs/REST-Service/API.md`
/// § The inbox stream: "each fleet server's own stream covers its own"; §
/// Claim an inbox item, the relay to a direct session's origin). A claim on a
/// direct session's item posted to the hub is taken at the origin, and the
/// origin's inbox stream says so at once, as for a claim taken there: a
/// `changed` frame naming the item's claim, for the claim and for its
/// release. The hub's stream names no claim of the item: the hub holds none.
///
/// @spec specs/REST-Service/API.md#inbox-stream
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_claim_wakes_the_origins_inbox_stream_and_not_the_hubs() {
    let relay = ClaimRelay::start(None).await;
    let item = relay.item.clone();
    let claimant = "evaluation-scheduler:one";
    let mut origin = InboxStream::open(&relay.origin.url).await;
    let mut hub = InboxStream::open(&relay.hub.url).await;

    let (status, body) = relay.hub.claim(&item, claimant).await;
    assert_eq!(status, 200, "the origin's claim is relayed: {body}");
    let claimed = origin.claim_change(&item, STREAM_WOKEN).await;
    assert!(
        claimed.is_some(),
        "the origin's stream names the claim at once"
    );

    let (status, _) = relay.hub.release(&item, claimant).await;
    assert_eq!(status, 204);
    let released = origin.claim_change(&item, STREAM_WOKEN).await;
    assert!(
        released.is_some(),
        "the origin's stream names the release at once"
    );
    assert_eq!(relay.origin.holder(&item), None);

    assert_eq!(
        hub.claim_change(&item, RELAY_QUIET * 2).await,
        None,
        "the hub's stream names no claim of the item: the hub holds none"
    );
    relay.upstream.shutdown();
    relay.pool.shutdown();
}

/// FM25 S3b (daemon-channel kinds `claimItem` and `releaseClaim`, "the same
/// session rule as for `prompt`"). The origin takes a relayed claim only for
/// a session it sends that hub. The hub lists a second waiting session under
/// the same origin device, uploaded by another daemon of that machine (an
/// isolated one, which holds no reverse stream); the daemon holding the
/// stream never sent it there, though its own inbox lists that item too.
/// A claim and a release relayed for it are answered `404
/// session_not_found`, and the origin's claims do not change; a claim for
/// the session it sent is taken.
///
/// @spec specs/REST-Service/API.md#claim-an-inbox-item
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_down_the_reverse_stream_is_taken_only_for_a_session_sent_there() {
    let relay = ClaimRelay::start(None).await;
    let isolated_recordings = relay.recordings.with_file_name("isolated-recordings");
    let at_ms = u64::try_from(relay.now.timestamp_millis()).unwrap() + 5_000;
    let (other, other_item) =
        waiting_direct_session(&relay.origin, &isolated_recordings, at_ms).await;
    let isolated_pool = pool_for(Some(&relay.hub.url));
    let isolated = DirectUpstream::start(
        isolated_pool.clone(),
        isolated_recordings,
        ORIGIN_DEVICE.to_string(),
        Arc::new(ah_server::direct_upstream::AppStateLocalSessions::new(
            (*relay.origin.state).clone(),
        )),
        DirectUpstreamConfig {
            reverse_stream: false,
            ..fast_config()
        },
    );
    assert!(wait_until(RELAY_DUE, || !isolated_pool.status().is_empty()).await);
    isolated.session_started(&other);
    relay.listed_on_the_hub(&other_item).await;
    assert!(
        relay.origin.inbox_ids().await.contains(&other_item),
        "premise: the origin's own inbox lists the item"
    );
    assert!(
        !outbox_path(&relay.recordings, &other, "hub").exists(),
        "premise: the daemon holding the stream never sent the session"
    );

    let (status, body) = relay.hub.claim(&other_item, "evaluation-scheduler:one").await;
    assert_eq!(
        (status, body["code"].as_str()),
        (404, Some("session_not_found")),
        "{body}"
    );
    assert_eq!(relay.origin.holder(&other_item), None, "no claim is taken");
    assert_eq!(relay.hub.holder(&other_item), None, "nor on the hub");

    // The origin's own scheduler holds it; a relayed release does not free it.
    let now = u64::try_from(
        ah_rest_server::cache_warmth::WarmthClock::now(relay.clock.as_ref()).timestamp_millis(),
    )
    .unwrap();
    relay
        .origin
        .claims
        .claim(&other_item, "evaluation-scheduler:local", now)
        .expect("claim");
    let (status, body) = relay.hub.release(&other_item, "evaluation-scheduler:local").await;
    assert_eq!(
        (status, body["code"].as_str()),
        (404, Some("session_not_found")),
        "{body}"
    );
    assert_eq!(
        relay.origin.holder(&other_item).as_deref(),
        Some("evaluation-scheduler:local"),
        "nothing is released for a session not sent there"
    );

    let (status, body) = relay.hub.claim(&relay.item, "evaluation-scheduler:one").await;
    assert_eq!(status, 200, "the session sent there is claimed: {body}");
    assert_eq!(
        relay.origin.holder(&relay.item).as_deref(),
        Some("evaluation-scheduler:one")
    );
    isolated.shutdown();
    isolated_pool.shutdown();
    relay.upstream.shutdown();
    relay.pool.shutdown();
}

/// A Manager LLM that answers as its script says, but only once the test
/// lets it, so the test can look at the claims while the Manager decides.
struct GatedRelayLlm {
    inner: Arc<ah_manager_agent::decision::ScriptedManagerLlm>,
    asked: tokio::sync::Semaphore,
    gate: tokio::sync::Semaphore,
}

#[async_trait::async_trait]
impl ah_manager_agent::decision::ManagerLlm for GatedRelayLlm {
    async fn respond(
        &self,
        situation: ah_manager_agent::decision::ManagerSituation,
        prompt: &str,
    ) -> Result<String, ah_manager_agent::decision::ManagerLlmError> {
        self.asked.add_permits(1);
        self.gate.acquire().await.expect("gate open").forget();
        self.inner.respond(situation, prompt).await
    }
}

/// A gated Manager that answers questions, and the scheduler setup over it.
fn gated_manager() -> (
    Arc<GatedRelayLlm>,
    ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup,
) {
    let scripted = Arc::new(ah_manager_agent::decision::ScriptedManagerLlm::new().with(
        ah_manager_agent::decision::ManagerSituation::AnswerImplementerQuestion,
        r#"{"action":"answer_blocking_question","answer":"JWT (Recommended)"}"#,
    ));
    let llm = Arc::new(GatedRelayLlm {
        inner: scripted,
        asked: tokio::sync::Semaphore::new(0),
        gate: tokio::sync::Semaphore::new(0),
    });
    let setup = ah_rest_server::evaluation_scheduler::ManagerEvaluationSetup::new(llm.clone());
    (llm, setup)
}

/// Wait until `llm` is asked once more; panics after [`RELAY_DUE`].
async fn asked(llm: &GatedRelayLlm) {
    tokio::time::timeout(RELAY_DUE, llm.asked.acquire())
        .await
        .expect("the Manager is asked")
        .expect("open")
        .forget();
}

/// The live claim `server` holds on `item` once `done` holds of it, or as it
/// reads after [`RELAY_DUE`].
async fn holder_once(
    server: &StateServer,
    item: &str,
    done: impl Fn(&Option<String>) -> bool,
) -> Option<String> {
    let until = tokio::time::Instant::now() + RELAY_DUE;
    loop {
        let holder = server.holder(item);
        if done(&holder) || tokio::time::Instant::now() >= until {
            return holder;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What `server`'s recorder received for `session_id` once something did,
/// or after [`RELAY_DUE`].
async fn frames_once(
    server: &StateServer,
    session_id: &str,
) -> Vec<ah_rest_server::test_harness::test_controller::InjectedFrame> {
    let until = tokio::time::Instant::now() + RELAY_DUE;
    loop {
        let frames = server.controller.injected_frames(session_id).await;
        if !frames.is_empty() || tokio::time::Instant::now() >= until {
            return frames;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The Manager's answer as the recorder's question pipe receives it.
fn relayed_answer() -> Vec<ah_rest_server::test_harness::test_controller::InjectedFrame> {
    vec![
        ah_rest_server::test_harness::test_controller::InjectedFrame::ManagerQuestionAnswer(
            b"JWT (Recommended)".to_vec(),
        ),
    ]
}

/// What a scheduler's Manager decided, and every scheduler's evaluation
/// after it, for an item of a direct session: exactly one answer reaches
/// the origin's recorder, nothing is delivered on the hub, the origin's
/// claim is released, and past the scheduler's minute retry the Manager is
/// not asked again.
async fn answered_once(relay: &ClaimRelay, llm: &GatedRelayLlm, claimant: &str) {
    let item = &relay.item;
    let held = holder_once(&relay.origin, item, Option::is_some).await;
    assert_eq!(
        held.as_deref(),
        Some(claimant),
        "the scheduler's claim is held at the origin while its Manager decides"
    );
    assert_eq!(
        relay.hub.holder(item),
        None,
        "the hub keeps no claim of its own"
    );
    llm.gate.add_permits(1);
    let frames = frames_once(&relay.origin, &relay.session).await;
    assert_eq!(
        frames,
        relayed_answer(),
        "the origin's session receives the Manager's answer through its recorder"
    );
    assert!(
        relay.hub.controller.injected_frames(&relay.session).await.is_empty(),
        "nothing is delivered on the hub"
    );
    let released = holder_once(&relay.origin, item, Option::is_none).await;
    assert_eq!(released, None, "the claim is released at the origin");
    // Past `EVALUATION_RETRY`: a decision refused at the origin is evaluated
    // again a minute later, asking the Manager again.
    llm.gate.add_permits(4);
    relay.at(chrono::Duration::minutes(54) + chrono::Duration::seconds(61));
    tokio::time::sleep(RELAY_QUIET).await;
    relay.at(chrono::Duration::minutes(56) + chrono::Duration::seconds(30));
    tokio::time::sleep(RELAY_QUIET).await;
    assert_eq!(
        llm.asked.available_permits(),
        0,
        "the Manager is asked once in all, over more than a minute of the scheduler's time"
    );
    assert_eq!(
        relay.origin.controller.injected_frames(&relay.session).await,
        relayed_answer(),
        "one answer, delivered once"
    );
}

/// FM25 S3b, the daemon variant (`specs/Manager-Agent.md` § The evaluation
/// scheduler, "Sessions on other servers"). A's scheduler, whose fleet is
/// the hub (over the daemon's own connection pool, `UpstreamBroker`),
/// evaluates an item of B's direct session, which the hub lists from B's
/// upload. A claims it on the hub, and the hub takes the claim at B; A's
/// Manager decides; the decision goes to the hub and down B's reverse
/// stream, where B finds the claim held by A and delivers: B's recorder
/// receives the answer exactly once, and the Manager is asked once.
///
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/REST-Service/API.md#claim-an-inbox-item
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_daemons_manager_answers_a_direct_session_through_the_hub() {
    let relay = ClaimRelay::start(None).await;
    let (llm, setup) = gated_manager();
    let claimant = setup.claimant.wire();
    let a_pool = pool_for(Some(&relay.hub.url));
    assert!(
        wait_until(RELAY_DUE, || a_pool.status().iter().any(|status| status
            .state
            == ah_server::server_pool::ConnectionState::Online))
        .await,
        "premise: A reaches the hub"
    );
    let a_config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    a_config.manager_evaluation.install(setup);
    a_config
        .fleet_upstream
        .install(Arc::new(ah_server::upstream::UpstreamBroker::start(
            a_pool.clone(),
        )));
    let a_controller =
        Arc::new(ah_rest_server::test_harness::test_controller::TestTaskController::new());
    let a = Box::pin(
        ah_rest_server::test_harness::rest_harness::RestHarness::start_with_config(
            a_controller.clone(),
            a_config,
        ),
    )
    .await;
    a.cache_warmth.use_clock(relay.clock.clone());
    // The harness installs the clock after A started: a viewing heartbeat for
    // a session of A's own wakes A's scheduler to read its fleet and plan on
    // the test clock. That session never waits, so it holds nothing.
    let idle = a.create_session().await;
    a.set_session_status(&idle, SessionStatus::Running).await;
    let viewed = reqwest::Client::new()
        .put(format!("{}/api/v1/sessions/{idle}/viewing", a.rest_url))
        .send()
        .await
        .expect("PUT viewing");
    assert_eq!(viewed.status().as_u16(), 204);

    relay.at(chrono::Duration::minutes(54));
    asked(&llm).await;
    answered_once(&relay, &llm, &claimant).await;
    assert!(
        a_controller.injected_frames(&relay.session).await.is_empty(),
        "nothing is delivered on A"
    );
    relay.upstream.shutdown();
    relay.pool.shutdown();
    a_pool.shutdown();
}

/// FM25 S3b, the hub variant (`specs/Manager-Agent.md` § The evaluation
/// scheduler, "Sessions on other servers": the claim of a direct session's
/// item is taken at the session's origin, "so the hub's scheduler and the
/// origin's scheduler never both decide the item"). The hub's own
/// scheduler evaluates the direct session's item it lists: it claims it at
/// B, down B's reverse stream, holds no claim of its own, and its decision
/// goes down the same stream, where B finds the claim held and delivers once.
///
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_the_hubs_manager_answers_a_direct_session_at_its_origin() {
    let (llm, setup) = gated_manager();
    let claimant = setup.claimant.wire();
    let relay = ClaimRelay::start(Some(setup)).await;
    relay.at(chrono::Duration::minutes(54));
    asked(&llm).await;
    answered_once(&relay, &llm, &claimant).await;
    relay.upstream.shutdown();
    relay.pool.shutdown();
}

// ---------------------------------------------------------------------------
// FHA-M5: a hub's cutover. For a while after a cutover that has not yet
// brought over an API key or a session row a hub answers `401`, `403` or
// `404`; the daemon retries them for `[hub] cutover-buffer` and stops the
// session's upload visibly past it (`ah_server::upload_refusal`).
// ---------------------------------------------------------------------------

/// A stand-in hub in a cutover: it keeps a session's records by sequence
/// number, as a hub's high-water mark does, and answers every append
/// [`CutoverHub::refusing`] (a status code; 0 accepts) while that is set.
#[derive(Default)]
struct CutoverHub {
    refusing: std::sync::atomic::AtomicU16,
    /// Appends answered with a refusal.
    refused: AtomicUsize,
    /// Per session, the highest record the hub holds.
    held: Mutex<std::collections::HashMap<String, u64>>,
    /// Per session, every record the hub stored, in the order it stored them:
    /// a record it already held is not stored again.
    stored: Mutex<BTreeMap<String, Vec<u64>>>,
    /// The first record of each accepted append.
    accepted_from: Mutex<Vec<u64>>,
}

impl CutoverHub {
    fn refusing(status: StatusCode) -> Arc<Self> {
        let hub = Self::default();
        hub.refusing.store(status.as_u16(), Ordering::SeqCst);
        Arc::new(hub)
    }

    /// What the hub stored of the one session a test sends it.
    fn stored(&self) -> Vec<u64> {
        let stored = self.stored.lock().unwrap();
        assert!(stored.len() <= 1, "more than one session: {stored:?}");
        stored.values().next().cloned().unwrap_or_default()
    }

    /// What the hub stored of `session_id`.
    fn stored_of(&self, session_id: &str) -> Vec<u64> {
        self.stored.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }
}

async fn start_cutover_hub(hub: Arc<CutoverHub>) -> String {
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(|| async {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({"sessionId": "s", "origin": "o"})),
                )
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(
                move |axum::extract::Path(id): axum::extract::Path<String>,
                      headers: axum::http::HeaderMap| {
                    let hub = hub.clone();
                    async move {
                        let refusing = hub.refusing.load(Ordering::SeqCst);
                        if refusing != 0 {
                            hub.refused.fetch_add(1, Ordering::SeqCst);
                            return StatusCode::from_u16(refusing).unwrap().into_response();
                        }
                        let number = |name: &str| {
                            headers
                                .get(name)
                                .and_then(|value| value.to_str().ok())
                                .and_then(|value| value.parse::<u64>().ok())
                                .unwrap_or_default()
                        };
                        let last = number("x-ah-last-event-seq");
                        let first = last + 1 - number("x-ah-frame-count").min(last);
                        hub.accepted_from.lock().unwrap().push(first);
                        let mut held = hub.held.lock().unwrap();
                        let held = held.entry(id.clone()).or_default();
                        let before = *held;
                        hub.stored
                            .lock()
                            .unwrap()
                            .entry(id)
                            .or_default()
                            .extend((first..=last).filter(|seq| *seq > before));
                        *held = (*held).max(last);
                        axum::Json(ah_rest_api_contract::RecordingAppendResponse {
                            acknowledged_seq: *held,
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

/// An upstream of a live session to the cutover hub at `url`, sending
/// `batch_records` records per append, with a cutover window of `window`.
async fn cutover_upstream(
    recordings: &Path,
    url: &str,
    session_id: &str,
    batch_records: usize,
    window: Duration,
) -> (DirectUpstream, ServerConnectionPool) {
    let pool = pool_for(Some(url));
    let upstream = DirectUpstream::start(
        pool.clone(),
        recordings.to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        DirectUpstreamConfig {
            batch_records,
            cutover_buffer: window,
            ..fast_config()
        },
    );
    assert!(wait_until(Duration::from_secs(10), || !pool.status().is_empty()).await);
    upstream.session_started(session_id);
    (upstream, pool)
}

/// A hub that answers `403` for less than the cutover window, and then
/// accepts, holds every record of the session exactly once: the refusals
/// were retried, nothing was given up or skipped.
#[tokio::test(flavor = "current_thread")]
async fn a_403_shorter_than_the_cutover_window_loses_nothing() {
    let log = TestLog::new("cutover-403-short");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-cutover-short";
    write_events(tmp.path(), session_id, 10);
    let hub = CutoverHub::refusing(StatusCode::FORBIDDEN);
    let url = start_cutover_hub(hub.clone()).await;
    let (upstream, pool) =
        cutover_upstream(tmp.path(), &url, session_id, 3, Duration::from_secs(60)).await;

    assert!(
        wait_until(Duration::from_secs(20), || hub
            .refused
            .load(Ordering::SeqCst)
            >= 3)
        .await,
        "the hub is asked again while it refuses"
    );
    hub.refusing.store(0, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 10)
        })
        .await,
        "every record is acknowledged once the hub accepts: outbox {:?}, stored {:?}, log {}",
        read_outbox(tmp.path(), session_id, "hub"),
        hub.stored(),
        log.path.display(),
    );
    assert_eq!(
        hub.stored(),
        (1..=10).collect::<Vec<u64>>(),
        "each record once, in order"
    );
    let outbox = read_outbox(tmp.path(), session_id, "hub").unwrap();
    assert!(outbox.abandoned.is_none());
    assert!(upload_stopped(tmp.path(), session_id).is_none());
    // One WARN for the run of refusals, its retries at DEBUG.
    assert_eq!(
        log.lines_with(&[
            "WARN",
            "upstream_session_refused_for_now",
            session_id,
            "403"
        ])
        .len(),
        1,
        "the run of refusals is logged at WARN once"
    );
    assert!(
        log.lines_with(&["DEBUG", "upstream_session_refused_for_now", session_id]).len() >= 2,
        "its retries are logged at DEBUG"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A `403` that outlasts the cutover window stops the session's upload
/// visibly: the upload-stopped marker names the status and the server, and
/// the records stay in `events.ahr`. Once the hub is right again, a daemon
/// start resumes the upload from the outbox and removes the marker.
#[tokio::test(flavor = "current_thread")]
async fn a_403_past_the_cutover_window_stops_with_the_marker_and_a_restart_resumes_it() {
    let log = TestLog::new("cutover-403-past");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-cutover-past";
    write_events(tmp.path(), session_id, 4);
    let hub = CutoverHub::refusing(StatusCode::FORBIDDEN);
    let url = start_cutover_hub(hub.clone()).await;
    let (upstream, pool) =
        cutover_upstream(tmp.path(), &url, session_id, 256, Duration::from_secs(1)).await;

    assert!(
        wait_until(Duration::from_secs(20), || upload_stopped(
            tmp.path(),
            session_id
        )
        .is_some())
        .await,
        "the upload stops past the window: log {}",
        log.path.display()
    );
    assert!(
        hub.refused.load(Ordering::SeqCst) >= 2,
        "the refusal was retried within the window before the upload stopped"
    );
    let marker = upload_stopped(tmp.path(), session_id).expect("the stop is marked");
    assert_eq!(
        pool.status_of("hub").map(|status| status.stopped_uploads),
        Some(1),
        "ah servers status counts the stopped upload"
    );
    assert_eq!(marker.status, Some(403));
    assert_eq!(marker.server.as_deref(), Some("hub"));
    assert_eq!(marker.acknowledged_seq, 0);
    assert!(
        marker.reason.contains("longer than the cutover window"),
        "{}",
        marker.reason
    );
    assert_eq!(
        log.lines_with(&["upstream_session_upload_stopped", session_id]).len(),
        1
    );
    let events = ah_rest_server::ahr_events::reconstruct_session_events(
        &ah_rest_server::ahr_events::events_ahr_path(tmp.path(), session_id),
    )
    .unwrap();
    assert_eq!(events.len(), 4, "the records stay in events.ahr");
    // Nothing more is sent for it by this daemon.
    let refused = hub.refused.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(hub.refused.load(Ordering::SeqCst), refused);
    upstream.shutdown();
    pool.shutdown();
    drop(upstream);

    // The hub is right again, and the daemon starts again.
    hub.refusing.store(0, Ordering::SeqCst);
    let (restarted, restarted_pool) =
        cutover_upstream(tmp.path(), &url, session_id, 256, Duration::from_secs(1)).await;
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 4)
        })
        .await,
        "the restarted daemon sends the session: outbox {:?}, log {}",
        read_outbox(tmp.path(), session_id, "hub"),
        log.path.display()
    );
    assert_eq!(hub.stored(), vec![1, 2, 3, 4], "each record once");
    assert!(
        wait_until(Duration::from_secs(5), || upload_stopped(
            tmp.path(),
            session_id
        )
        .is_none())
        .await,
        "the marker is removed once the upload resumes"
    );
    assert_eq!(
        log.lines_with(&["upstream_session_upload_resumed", session_id]).len(),
        1
    );
    restarted.shutdown();
    restarted_pool.shutdown();
}

/// A `401` is this device's own credential for the server, not a cutover's
/// symptom: it is retried past the cutover window without a limit, so once
/// the credential is right again every record arrives exactly once, and the
/// upload never stopped.
#[tokio::test(flavor = "current_thread")]
async fn a_401_longer_than_the_cutover_window_is_retried_and_loses_nothing() {
    let log = TestLog::new("unauthorized-past-the-window");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-unauthorized";
    let other = "s-unauthorized-too";
    write_events(tmp.path(), session_id, 5);
    write_events(tmp.path(), other, 3);
    let hub = CutoverHub::refusing(StatusCode::UNAUTHORIZED);
    let url = start_cutover_hub(hub.clone()).await;
    let window = Duration::from_millis(500);
    let (upstream, pool) = cutover_upstream(tmp.path(), &url, session_id, 2, window).await;
    upstream.session_started(other);

    // Refused for well past the window.
    let refused_since = std::time::Instant::now();
    assert!(
        wait_until(Duration::from_secs(20), || {
            refused_since.elapsed() > window * 4 && hub.refused.load(Ordering::SeqCst) >= 3
        })
        .await
    );
    assert!(
        upload_stopped(tmp.path(), session_id).is_none(),
        "a 401 does not stop the upload"
    );
    hub.refusing.store(0, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 5)
        })
        .await,
        "every record is acknowledged once the credential is accepted: outbox {:?}, log {}",
        read_outbox(tmp.path(), session_id, "hub"),
        log.path.display(),
    );
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), other, "hub").is_some_and(|o| o.acked == 3)
        })
        .await
    );
    assert_eq!(
        hub.stored_of(session_id),
        vec![1, 2, 3, 4, 5],
        "each record once, in order"
    );
    assert_eq!(hub.stored_of(other), vec![1, 2, 3]);
    assert!(upload_stopped(tmp.path(), session_id).is_none());
    assert!(log.lines_with(&["upstream_session_upload_stopped"]).is_empty());
    // A 401 is the device's credential: one WARN for the server, however many
    // of its sessions are refused, in the first ten minutes.
    let warned = log.lines_with(&["WARN", "upstream_session_unauthorized"]);
    assert_eq!(warned.len(), 1, "one WARN per server: {warned:?}");
    assert!(
        !log.lines_with(&["DEBUG", "upstream_session_unauthorized", "sessions=2"])
            .is_empty(),
        "the repeats count the sessions refused"
    );
    upstream.shutdown();
    pool.shutdown();
}

/// A daemon restarted while its hub answers `403` resumes the session's
/// upload from its outbox (`upstream/<server>.json`) once the hub accepts:
/// the records the hub acknowledged before the refusals are not sent again,
/// and the hub ends up with every record exactly once.
#[tokio::test(flavor = "current_thread")]
async fn a_daemon_restarted_during_a_403_window_resumes_from_its_outbox() {
    let log = TestLog::new("cutover-403-restart");
    let tmp = tempfile::tempdir().unwrap();
    let session_id = "s-cutover-restart";
    // One writer for the whole recording, as the daemon's recorder keeps.
    let registry = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        tmp.path().to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let write = |records: std::ops::Range<u32>| {
        for i in records {
            let event = SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                format!("line {i}"),
                None,
                1_700_000_000_000 + u64::from(i),
            );
            registry.write_event(session_id, &event, i).expect("write an event");
        }
        registry.flush_session(session_id);
    };
    write(0..6);
    let hub = Arc::new(CutoverHub::default());
    let url = start_cutover_hub(hub.clone()).await;
    let window = Duration::from_secs(60);
    let (first, first_pool) = cutover_upstream(tmp.path(), &url, session_id, 3, window).await;
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 6)
        })
        .await,
        "the first records reach the hub"
    );
    // The cutover begins, and the session records more.
    hub.refusing.store(StatusCode::FORBIDDEN.as_u16(), Ordering::SeqCst);
    write(6..10);
    first.events_written(session_id);
    assert!(
        wait_until(Duration::from_secs(20), || hub
            .refused
            .load(Ordering::SeqCst)
            >= 2)
        .await,
        "the hub refuses the new records"
    );
    // The daemon restarts during the refusals.
    first.shutdown();
    first_pool.shutdown();
    drop(first);
    assert!(
        read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.abandoned.is_none()),
        "the refusals inside the window gave nothing up"
    );
    let accepted_before = hub.accepted_from.lock().unwrap().len();
    let (second, second_pool) = cutover_upstream(tmp.path(), &url, session_id, 3, window).await;
    hub.refusing.store(0, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(20), || {
            read_outbox(tmp.path(), session_id, "hub").is_some_and(|o| o.acked == 10)
        })
        .await,
        "the restarted daemon sends the rest: outbox {:?}, stored {:?}, log {}",
        read_outbox(tmp.path(), session_id, "hub"),
        hub.stored(),
        log.path.display(),
    );
    assert_eq!(
        hub.stored(),
        (1..=10).collect::<Vec<u64>>(),
        "each record once, in order"
    );
    let resumed_from = hub.accepted_from.lock().unwrap()[accepted_before];
    assert_eq!(
        resumed_from, 7,
        "the restarted daemon resumes after what the hub acknowledged"
    );
    assert!(upload_stopped(tmp.path(), session_id).is_none());
    second.shutdown();
    second_pool.shutdown();
}

// ---------------------------------------------------------------------------
// OBS-M16 (l): the registrations a reconnect owes go in bulk
// (`PUT /api/v1/direct-sessions`, specs/REST-Service/API.md as committed in
// ada4c67d2151 and a0fa473cca2b on `hub-perf-direct-bulk-spec-wip`).
//
// Mocks: a loopback stand-in for the hub, because the hub's bulk route is the
// hub owner's (roster's Build E) and does not exist yet. The stand-in answers
// the way the spec says, and records what the daemon sent: how many requests
// reached it and how large each was, which a real hub cannot say per test.
// The daemon, its upload worker, the pool and the outbox files are real.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum BulkMode {
    /// Every entry registered.
    Accept,
    /// An id containing `gone` is `gone`, one containing `refused` is
    /// `refused`, the others registered.
    Mixed,
    /// A request of more than this many sessions is `413` with the limit.
    Limit(usize),
    /// No bulk route here: `404`.
    Missing,
    /// The first bulk request fails as a whole with `503`, writing nothing.
    FailFirst,
    /// Every bulk request is a whole-request `401` (an expired credential).
    Unauthorized,
    /// Every bulk request is a `400` (malformed: this daemon's bug).
    Malformed,
    /// Every bulk request is a whole-request `403`.
    Forbidden,
}

#[derive(Default)]
struct BulkCounts {
    per_session: AtomicUsize,
    bulk_requests: AtomicUsize,
    /// The size of each bulk request the stand-in accepted.
    accepted_sizes: Mutex<Vec<usize>>,
    /// The health probe answers `503` while set (a staged outage).
    unhealthy: std::sync::atomic::AtomicBool,
}

async fn start_bulk_server(mode: BulkMode, counts: Arc<BulkCounts>) -> String {
    let per_session = counts.clone();
    let health = counts.clone();
    let bulk = counts;
    let app = Router::new()
        .route(
            "/api/v1/healthz",
            get(move || {
                let counts = health.clone();
                async move {
                    if counts.unhealthy.load(Ordering::SeqCst) {
                        StatusCode::SERVICE_UNAVAILABLE.into_response()
                    } else {
                        axum::Json(serde_json::json!({"status": "ok"})).into_response()
                    }
                }
            }),
        )
        .route("/api/v1/metrics/tokens", get(idle_sse))
        .route("/api/v1/daemon-channel", get(idle_sse))
        .route(
            "/api/v1/sessions/:id/direct",
            put(move || {
                let counts = per_session.clone();
                async move {
                    counts.per_session.fetch_add(1, Ordering::SeqCst);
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
                let counts = bulk.clone();
                async move {
                    let nth = counts.bulk_requests.fetch_add(1, Ordering::SeqCst);
                    let sessions = body["sessions"].as_array().cloned().unwrap_or_default();
                    match mode {
                        BulkMode::Missing => return StatusCode::NOT_FOUND.into_response(),
                        BulkMode::Unauthorized => return StatusCode::UNAUTHORIZED.into_response(),
                        BulkMode::Malformed => return StatusCode::BAD_REQUEST.into_response(),
                        BulkMode::Forbidden => return StatusCode::FORBIDDEN.into_response(),
                        BulkMode::FailFirst if nth == 0 => {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        BulkMode::Limit(limit) if sessions.len() > limit => {
                            return (
                                StatusCode::PAYLOAD_TOO_LARGE,
                                axum::Json(serde_json::json!({
                                    "code": "too_many_sessions",
                                    "limit": limit,
                                })),
                            )
                                .into_response();
                        }
                        _ => {}
                    }
                    counts.accepted_sizes.lock().unwrap().push(sessions.len());
                    let results: Vec<serde_json::Value> = sessions
                        .iter()
                        .map(|session| {
                            let id = session["id"].as_str().unwrap_or_default();
                            if mode == BulkMode::Mixed && id.contains("gone") {
                                serde_json::json!({
                                    "id": id,
                                    "outcome": "gone",
                                    "code": "session_deleted",
                                    "message": "the session was deleted on this server",
                                })
                            } else if mode == BulkMode::Mixed && id.contains("refused") {
                                serde_json::json!({
                                    "id": id,
                                    "outcome": "refused",
                                    "code": "session_conflict",
                                    "message": "another origin holds the session",
                                })
                            } else {
                                serde_json::json!({
                                    "id": id,
                                    "outcome": "registered",
                                    "handle": {
                                        "scope": "host",
                                        "qualifier": "hub",
                                        "name": id,
                                        "display": format!("hub:{id}"),
                                    },
                                })
                            }
                        })
                        .collect();
                    axum::Json(serde_json::json!({ "sessions": results })).into_response()
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/recording/append",
            post(|headers: axum::http::HeaderMap| async move {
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

/// A daemon whose live `ids` are all owed to the stand-in when its server joins
/// the pool, so the first connection's pass sees every one of them.
struct BulkRun {
    tmp: tempfile::TempDir,
    upstream: DirectUpstream,
    pool: ServerConnectionPool,
}

async fn bulk_run(ids: &[String], mode: BulkMode, counts: Arc<BulkCounts>) -> BulkRun {
    let url = start_bulk_server(mode, counts).await;
    let tmp = tempfile::tempdir().unwrap();
    for id in ids {
        write_events(tmp.path(), id, 1);
    }
    let pool = empty_pool();
    let upstream = DirectUpstream::start(
        pool.clone(),
        tmp.path().to_path_buf(),
        "device-a".to_string(),
        Arc::new(RunningSessions),
        fast_config(),
    );
    for id in ids {
        upstream.session_started(id);
    }
    pool.reconcile(&catalog_of(&[("hub", &url)], None));
    BulkRun {
        tmp,
        upstream,
        pool,
    }
}

impl BulkRun {
    fn registered(&self, id: &str) -> bool {
        read_outbox(self.tmp.path(), id, "hub").is_some_and(|outbox| outbox.is_registered())
    }

    fn abandoned(&self, id: &str) -> bool {
        read_outbox(self.tmp.path(), id, "hub").is_some_and(|outbox| outbox.abandoned.is_some())
    }

    fn finish(self) {
        self.upstream.shutdown();
        self.pool.shutdown();
    }
}

fn ids(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("s-{n:03}")).collect()
}

/// 250 live sessions on one reconnect are 3 requests (100, 100, 50), not 250.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_registers_250_sessions_in_three_requests() {
    let _log = TestLog::new("bulk-250");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(250);
    let run = bulk_run(&all, BulkMode::Accept, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(30), || all
            .iter()
            .all(|id| run.registered(id)))
        .await,
        "every session is registered"
    );
    assert_eq!(*counts.accepted_sizes.lock().unwrap(), vec![100, 100, 50]);
    assert_eq!(counts.bulk_requests.load(Ordering::SeqCst), 3);
    assert_eq!(
        counts.per_session.load(Ordering::SeqCst),
        0,
        "no per-session PUT"
    );
    run.finish();
}

/// Each entry's outcome is applied to its own session: registered ones are
/// registered, a `gone` one is given up (the server deleted it), a `refused`
/// one stops its upload visibly with the upload-stopped marker (FHA-M5: a
/// refusal is retried at the next daemon start, so it is not given up), and
/// none fails the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mixed_answer_is_applied_session_by_session() {
    let _log = TestLog::new("bulk-mixed");
    let counts = Arc::new(BulkCounts::default());
    let all: Vec<String> = ["s-a", "s-b", "s-gone-1", "s-refused-1", "s-c", "s-d"]
        .iter()
        .map(|id| (*id).to_string())
        .collect();
    let run = bulk_run(&all, BulkMode::Mixed, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(20), || {
            ["s-a", "s-b", "s-c", "s-d"].iter().all(|id| run.registered(id))
                && run.abandoned("s-gone-1")
                && upload_stopped(run.tmp.path(), "s-refused-1").is_some()
        })
        .await,
        "registered ones registered, the gone one given up, the refused one stopped"
    );
    assert!(!run.abandoned("s-refused-1"), "a refusal is not a deletion");
    assert!(!run.registered("s-gone-1") && !run.registered("s-refused-1"));
    assert_eq!(
        counts.bulk_requests.load(Ordering::SeqCst),
        1,
        "one request for all six"
    );
    assert_eq!(counts.per_session.load(Ordering::SeqCst), 0);
    run.finish();
}

/// A `413` names a smaller limit: the daemon sends the same sessions again in
/// chunks of that size, and writes nothing twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_413_with_a_smaller_limit_makes_the_daemon_chunk_to_it() {
    let _log = TestLog::new("bulk-413");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(100);
    let run = bulk_run(&all, BulkMode::Limit(40), counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(20), || all
            .iter()
            .all(|id| run.registered(id)))
        .await,
        "every session is registered"
    );
    assert_eq!(*counts.accepted_sizes.lock().unwrap(), vec![40, 40, 20]);
    assert_eq!(
        counts.bulk_requests.load(Ordering::SeqCst),
        4,
        "the 413 and three chunks"
    );
    assert_eq!(counts.per_session.load(Ordering::SeqCst), 0);
    run.finish();
}

/// A server without the route (`404`) is asked once on the connection; every
/// session then registers on its own, and the bulk route is not tried again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_without_the_route_is_probed_once_and_gets_per_session_puts() {
    let _log = TestLog::new("bulk-missing");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(5);
    let run = bulk_run(&all, BulkMode::Missing, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(20), || all
            .iter()
            .all(|id| run.registered(id)))
        .await,
        "every session is registered on its own"
    );
    // More passes happen; none asks the bulk route again.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        counts.bulk_requests.load(Ordering::SeqCst),
        1,
        "one probe per connection"
    );
    assert_eq!(counts.per_session.load(Ordering::SeqCst), 5);
    run.finish();
}

/// A failure of the whole request (`503`) writes nothing; the daemon asks
/// again under its backoff and the sessions are registered by the next one,
/// still in bulk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_request_failure_writes_nothing_and_is_retried() {
    let _log = TestLog::new("bulk-5xx");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(8);
    let run = bulk_run(&all, BulkMode::FailFirst, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(20), || all
            .iter()
            .all(|id| run.registered(id)))
        .await,
        "every session is registered after the retry"
    );
    assert_eq!(
        counts.bulk_requests.load(Ordering::SeqCst),
        2,
        "the failure and the retry"
    );
    assert_eq!(*counts.accepted_sizes.lock().unwrap(), vec![8]);
    assert_eq!(
        counts.per_session.load(Ordering::SeqCst),
        0,
        "no per-session fallback on a 5xx"
    );
    run.finish();
}

/// An expired credential (`401` to the whole request) is not a missing route:
/// no session falls back to its own PUT (that would be one failing request per
/// session), nothing is registered, and the daemon asks again only under its
/// backoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_to_the_bulk_request_does_not_become_per_session_puts() {
    let _log = TestLog::new("bulk-401");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(33);
    let run = bulk_run(&all, BulkMode::Unauthorized, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(10), || counts
            .bulk_requests
            .load(Ordering::SeqCst)
            >= 1)
        .await,
        "the bulk request is made"
    );
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(
        counts.per_session.load(Ordering::SeqCst),
        0,
        "no per-session flood"
    );
    assert!(
        all.iter().all(|id| !run.registered(id)),
        "nothing registered"
    );
    let asked = counts.bulk_requests.load(Ordering::SeqCst);
    assert!(
        asked <= 8,
        "asked again only under the backoff, not once per pass ({asked} requests in ~1.2 s)"
    );
    run.finish();
}

/// A `400` is this daemon's own bug: the sessions still register, each on its
/// own, for this connection, and the bulk route is asked once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_400_to_the_bulk_request_registers_per_session_for_the_connection() {
    let _log = TestLog::new("bulk-400");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(4);
    let run = bulk_run(&all, BulkMode::Malformed, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(20), || all
            .iter()
            .all(|id| run.registered(id)))
        .await,
        "every session is registered on its own"
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        counts.bulk_requests.load(Ordering::SeqCst),
        1,
        "asked once per connection"
    );
    assert_eq!(counts.per_session.load(Ordering::SeqCst), 4);
    run.finish();
}

/// A whole-request `403` (valid credential, not allowed) is not retried: one
/// request on the connection, no per-session PUT, nothing abandoned, and the
/// next connection asks once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_403_to_the_bulk_request_ends_registering_for_the_connection_only() {
    let _log = TestLog::new("bulk-403");
    let counts = Arc::new(BulkCounts::default());
    let all = ids(6);
    let run = bulk_run(&all, BulkMode::Forbidden, counts.clone()).await;
    assert!(
        wait_until(Duration::from_secs(10), || counts
            .bulk_requests
            .load(Ordering::SeqCst)
            >= 1)
        .await
    );
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert_eq!(
        counts.bulk_requests.load(Ordering::SeqCst),
        1,
        "exactly one request"
    );
    assert_eq!(
        counts.per_session.load(Ordering::SeqCst),
        0,
        "no per-session PUT"
    );
    assert!(
        all.iter().all(|id| !run.registered(id) && !run.abandoned(id)),
        "nothing registered, nothing given up for good"
    );
    // A new connection: the hub goes unreachable and comes back.
    let connects = run.pool.status().iter().map(|status| status.connects).max().unwrap_or(0);
    counts.unhealthy.store(true, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(20), || {
            run.pool
                .status()
                .iter()
                .any(|status| status.state != ah_server::server_pool::ConnectionState::Online)
        })
        .await,
        "the pool notices the outage"
    );
    counts.unhealthy.store(false, Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(30), || {
            run.pool.status().iter().any(|status| status.connects > connects)
        })
        .await,
        "the pool connects again"
    );
    assert!(
        wait_until(Duration::from_secs(10), || counts
            .bulk_requests
            .load(Ordering::SeqCst)
            >= 2)
        .await,
        "the next connection asks again"
    );
    run.finish();
}
