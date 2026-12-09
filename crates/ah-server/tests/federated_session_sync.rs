// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Federated-Remote-Daemon M2: coarse lifecycle sync and adaptive event
//! streaming over the M1 connection pool (`ah_server::lifecycle_sync`,
//! `ah_server::adaptive_stream`, `specs/Remote-Mode.md` §3.1–§3.2).
//!
//! - The lifecycle tests run the real `ah-rest-server` (its lifecycle feed,
//!   its session store, its session list) behind a loopback TCP relay that
//!   counts the connections the daemon side opens and can cut them all, as a
//!   network outage or a server crash does.
//! - The elevation test runs an upstream stand-in serving the session event
//!   and PTY streams, so it can count, on the server side, exactly when each
//!   fine-grained stream is opened and when the client drops it; the local
//!   consumers talk to the real control-socket loop.
//!
//! Each test writes its tracing output to its own log file and prints the
//! path and size only on failure.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_ipc::BoxedIpcStream;
use ah_rest_api_contract::{SessionLifecycleKind, SessionStatus};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_server::adaptive_stream::{AdaptiveStreamConfig, ElevatedFrame, ElevatedStreamKind};
use ah_server::lifecycle_sync::LifecycleSyncConfig;
use ah_server::rpc::client::{
    read_session_stream_frame, remote_sessions_on_stream, subscribe_session_events_on_stream,
    unsubscribe_session_events_on_stream,
};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::server_pool::{
    BackoffPolicy, CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig,
};
use ah_server::session_index::IndexChange;
use ah_server::test_support::NullTaskManager;
use ah_server::upstream::UpstreamBroker;
use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use tokio::task::JoinSet;
use tokio::time::Instant;

const API_KEY: &str = "frd-m2-fixture-key-4b2e";

// ---------------------------------------------------------------------------
// Per-test log
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-frd-m2-{name}-{}-{}.log",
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

    fn note(&self, message: impl AsRef<str>) {
        tracing::info!(target: "test", "{}", message.as_ref());
    }

    fn contents(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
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

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn entry(url: &str) -> ServerEntry {
    ServerEntry {
        fallback_urls: Vec::new(),
        url: url.to_string(),
        auth_mode: ServerAuthMode::ApiKey,
        api_key: Some(API_KEY.to_string()),
        api_key_file: None,
        user_id: None,
        enabled: true,
        ca_cert_file: None,
    }
}

fn catalog(url: &str) -> BTreeMap<String, ServerEntry> {
    BTreeMap::from([("hub".to_string(), entry(url))])
}

fn pool_config() -> ServerPoolConfig {
    ServerPoolConfig {
        backoff: BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(800),
            jitter: 0.2,
        },
        probe_interval: Duration::from_millis(200),
        probe_timeout: Duration::from_secs(2),
        stream_idle_timeout: Duration::from_secs(2),
        stability_window: Duration::from_millis(300),
        catalog_poll_interval: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    }
}

fn sync_config() -> LifecycleSyncConfig {
    LifecycleSyncConfig {
        retry_delay: Duration::from_millis(100),
        idle_timeout: Duration::from_secs(30),
        ..LifecycleSyncConfig::default()
    }
}

fn stream_config() -> AdaptiveStreamConfig {
    AdaptiveStreamConfig {
        retry_delay: Duration::from_millis(100),
        ..AdaptiveStreamConfig::default()
    }
}

/// Poll `condition` every 20 ms until it holds; panics after `timeout`.
async fn eventually(timeout: Duration, what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A listener on `addr` that survives rebinding the port of a stopped one.
fn listen(addr: SocketAddr) -> tokio::net::TcpListener {
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.set_reuseaddr(true).expect("SO_REUSEADDR");
    socket.bind(addr).expect("bind");
    socket.listen(64).expect("listen")
}

// ---------------------------------------------------------------------------
// Counting relay in front of the real server
// ---------------------------------------------------------------------------

/// A loopback TCP relay to the server. It counts the connections it accepts
/// (each is one connection the daemon side opened) and can cut every
/// connection and refuse new ones, then accept again on the same port.
struct Relay {
    addr: SocketAddr,
    target: Arc<Mutex<SocketAddr>>,
    accepted: Arc<AtomicUsize>,
    accept: Mutex<Option<tokio::task::JoinHandle<()>>>,
    connections: Arc<Mutex<JoinSet<()>>>,
}

impl Relay {
    fn start(target: SocketAddr) -> Self {
        let listener = listen("127.0.0.1:0".parse().unwrap());
        let addr = listener.local_addr().expect("relay address");
        let relay = Self {
            addr,
            target: Arc::new(Mutex::new(target)),
            accepted: Arc::new(AtomicUsize::new(0)),
            accept: Mutex::new(None),
            connections: Arc::new(Mutex::new(JoinSet::new())),
        };
        relay.serve(listener);
        relay
    }

    fn serve(&self, listener: tokio::net::TcpListener) {
        let target = self.target.clone();
        let accepted = self.accepted.clone();
        let connections = self.connections.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut inbound, _)) = listener.accept().await else {
                    return;
                };
                accepted.fetch_add(1, Ordering::SeqCst);
                let target = *target.lock().unwrap();
                connections.lock().unwrap().spawn(async move {
                    if let Ok(mut outbound) = tokio::net::TcpStream::connect(target).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
            }
        });
        *self.accept.lock().unwrap() = Some(task);
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// Cut every connection and stop listening.
    async fn cut(&self) {
        let accept = self.accept.lock().unwrap().take();
        if let Some(accept) = accept {
            accept.abort();
            let _ = accept.await;
        }
        let mut connections = std::mem::take(&mut *self.connections.lock().unwrap());
        connections.shutdown().await;
    }

    /// Listen again on the same port, relaying to `target`.
    fn restore(&self, target: SocketAddr) {
        *self.target.lock().unwrap() = target;
        self.serve(listen(self.addr));
    }
}

fn harness_config() -> ah_rest_server::ServerConfig {
    ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        enable_cors: true,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    }
}

fn server_addr(harness: &RestHarness) -> SocketAddr {
    harness.rest_url.trim_start_matches("http://").parse().expect("server address")
}

/// Launch a session on the server the way any client does: `POST
/// /api/v1/tasks`, directly (not through the daemon).
async fn launch_session(harness: &RestHarness, prompt: &str) -> String {
    let client =
        RestClient::from_url(&harness.rest_url, AuthConfig::with_api_key(API_KEY)).expect("client");
    let mut request = RestHarness::sample_task_request();
    request.prompt = prompt.to_string();
    let created = client.create_task(&request).await.expect("the server creates the task");
    created.session_ids.into_iter().next().expect("one session")
}

fn status_of(broker: &UpstreamBroker, session_id: &str) -> Option<SessionStatus> {
    broker.index().get_on("hub", session_id).map(|entry| entry.status)
}

// ---------------------------------------------------------------------------
// Coarse lifecycle sync
// ---------------------------------------------------------------------------

/// A session launched on a connected server reaches the daemon's index
/// through the lifecycle feed (not a list), with its server, status, agent
/// and timestamps; its status changes follow. The initial view is one list
/// resync; after an outage the daemon resumes from its cursor and the
/// server replays exactly what changed meanwhile, so the index converges
/// with no second resync. The feed and the resync list ride the pool's one
/// connection: one accepted connection before the outage, one after.
#[tokio::test(flavor = "current_thread")]
async fn test_coarse_lifecycle_sync_receives_new_remote_sessions() {
    let log = TestLog::new("coarse-sync");
    let controller = Arc::new(TestTaskController::new());
    let harness = RestHarness::start_with_config(controller, harness_config()).await;
    let relay = Relay::start(server_addr(&harness));
    let existing = launch_session(&harness, "existing before the daemon").await;
    log.note(format!(
        "server {} via relay {}",
        harness.rest_url,
        relay.url()
    ));

    let pool = ServerConnectionPool::new(pool_config(), Arc::new(CatalogOnlyResolver));
    pool.reconcile(&catalog(&relay.url()));
    let broker = UpstreamBroker::with_config(pool.clone(), sync_config(), stream_config());
    let mut changes = broker.index().subscribe();

    // The first view: one resync from the session list.
    eventually(Duration::from_secs(10), "the initial resync", || {
        broker
            .index()
            .sync_status_of("hub")
            .is_some_and(|s| s.full_resyncs == 1 && s.live)
            && status_of(&broker, &existing).is_some()
    })
    .await;

    // A new session arrives as a creation event.
    let launched = launch_session(&harness, "launched while the daemon watches").await;
    let created = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match changes.recv().await {
                Ok(IndexChange::Upserted { entry, kind }) if entry.session_id == launched => {
                    return (*entry, kind);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(error) => panic!("index changes closed: {error}"),
            }
        }
    })
    .await
    .expect("the new session reaches the index");
    assert_eq!(created.1, Some(SessionLifecycleKind::SessionCreated));
    assert_eq!(created.0.server, "hub");
    assert_eq!(created.0.status, SessionStatus::Queued);
    assert_eq!(created.0.agent.as_deref(), Some("claude"));
    assert!(created.0.created_at.is_some() && created.0.updated_at.is_some());
    assert_eq!(broker.index().server_of(&launched).as_deref(), Some("hub"));

    harness.set_session_status(&launched, SessionStatus::Running).await;
    eventually(Duration::from_secs(10), "the status change", || {
        status_of(&broker, &launched) == Some(SessionStatus::Running)
    })
    .await;
    let before = broker.index().sync_status_of("hub").expect("sync status");
    assert_eq!(
        before.full_resyncs, 1,
        "a creation and a status change need no resync"
    );
    assert_eq!(before.events_applied, 2, "{before:?}");
    assert_eq!(before.stream_opens, 1);
    assert_eq!(
        relay.accepted(),
        1,
        "the feed, the resync list and the probes share the pool's one connection"
    );

    // Outage: everything changing meanwhile is replayed on reconnect.
    relay.cut().await;
    eventually(Duration::from_secs(10), "the hub offline", || {
        pool.client("hub").is_none()
    })
    .await;
    let missed = launch_session(&harness, "launched while the daemon is offline").await;
    harness.set_session_status(&launched, SessionStatus::Completed).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(status_of(&broker, &missed), None, "the daemon is offline");
    relay.restore(server_addr(&harness));

    eventually(Duration::from_secs(15), "diff recovery", || {
        status_of(&broker, &missed) == Some(SessionStatus::Queued)
            && status_of(&broker, &launched) == Some(SessionStatus::Completed)
    })
    .await;
    let after = broker.index().sync_status_of("hub").expect("sync status");
    log.note(format!("after recovery: {after:?}"));
    assert_eq!(
        after.full_resyncs, 1,
        "a resumable cursor needs no resync: {after:?}"
    );
    assert_eq!(after.stream_opens, 2, "{after:?}");
    assert_eq!(
        after.events_replayed, 2,
        "exactly the two missed changes: {after:?}"
    );
    assert_eq!(broker.index().sessions_on("hub").len(), 3);
    assert_eq!(relay.accepted(), 2, "one connection after the outage");
    assert!(
        !log.contents().contains(API_KEY),
        "the key never reaches the log"
    );

    broker.shutdown();
    pool.shutdown();
    harness.shutdown();
}

/// A server restart starts a new feed epoch: the daemon's cursor names the
/// old one, so the server asks for a resync, and the index is rebuilt from
/// the session list (including a session created while the daemon was
/// away) instead of trusting a replay that cannot exist.
#[tokio::test(flavor = "current_thread")]
async fn lifecycle_sync_resyncs_from_the_session_list_after_a_server_restart() {
    let log = TestLog::new("restart-resync");
    let controller = Arc::new(TestTaskController::new());
    let first = RestHarness::start_with_config(controller.clone(), harness_config()).await;
    let database = first.db.clone();
    let relay = Relay::start(server_addr(&first));

    let pool = ServerConnectionPool::new(pool_config(), Arc::new(CatalogOnlyResolver));
    pool.reconcile(&catalog(&relay.url()));
    let broker = UpstreamBroker::with_config(pool.clone(), sync_config(), stream_config());
    let kept = launch_session(&first, "survives the restart").await;
    eventually(Duration::from_secs(10), "the first session", || {
        status_of(&broker, &kept).is_some()
    })
    .await;
    let cursor_before =
        broker.index().sync_status_of("hub").and_then(|s| s.cursor).expect("a cursor");

    relay.cut().await;
    first.shutdown();
    let second =
        RestHarness::start_with_config_and_database(controller, harness_config(), database).await;
    let while_away = launch_session(&second, "created while the daemon was away").await;
    relay.restore(server_addr(&second));

    eventually(
        Duration::from_secs(15),
        "the resync after the restart",
        || {
            broker.index().sync_status_of("hub").is_some_and(|s| s.full_resyncs == 2)
                && status_of(&broker, &while_away).is_some()
                && status_of(&broker, &kept).is_some()
        },
    )
    .await;
    let status = broker.index().sync_status_of("hub").expect("sync status");
    log.note(format!("after restart: {status:?}"));
    assert_eq!(
        status.events_replayed, 0,
        "nothing can be replayed across epochs"
    );
    let cursor_after = status.cursor.expect("a new cursor");
    let epoch = |cursor: &str| cursor.rsplit_once('-').map(|(epoch, _)| epoch.to_string());
    assert_ne!(epoch(&cursor_after), epoch(&cursor_before), "a new epoch");

    // And it is live again on the new epoch.
    let after = launch_session(&second, "after the resync").await;
    eventually(
        Duration::from_secs(10),
        "a live change after the resync",
        || status_of(&broker, &after).is_some(),
    )
    .await;
    assert_eq!(
        broker.index().sync_status_of("hub").map(|s| s.full_resyncs),
        Some(2)
    );

    broker.shutdown();
    pool.shutdown();
    second.shutdown();
}

// ---------------------------------------------------------------------------
// Adaptive streaming against a counting stand-in
// ---------------------------------------------------------------------------

#[derive(Default)]
struct StreamCounters {
    accepted: AtomicUsize,
    events_opened: AtomicUsize,
    events_open: AtomicUsize,
    pty_opened: AtomicUsize,
    pty_open: AtomicUsize,
    pty_frames: AtomicUsize,
    /// The `events/head` answer's `lastEventId`; `None`: the route is
    /// missing (a server older than it).
    head: Mutex<Option<String>>,
    /// The query of each events stream open, in order.
    events_queries: Mutex<Vec<Option<String>>>,
}

/// Counts a stream open while it lives: the server drops it with the
/// response body, i.e. when the client resets or closes the stream.
struct OpenGuard(Arc<StreamCounters>, fn(&StreamCounters) -> &AtomicUsize);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        (self.1)(&self.0).fetch_sub(1, Ordering::SeqCst);
    }
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("ApiKey {API_KEY}"))
}

const REMOTE_SESSION: &str = "remote-session-1";

fn stand_in(counters: Arc<StreamCounters>) -> Router {
    let events = counters.clone();
    let head = counters.clone();
    let pty = counters;
    Router::new()
        .route(
            "/api/v1/sessions/:id/events/head",
            get(move |headers: HeaderMap| {
                let counters = head.clone();
                async move {
                    if !authorized(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    match counters.head.lock().unwrap().clone() {
                        Some(id) => {
                            axum::Json(serde_json::json!({"lastEventId": id})).into_response()
                        }
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/api/v1/healthz",
            get(|| async { axum::Json(serde_json::json!({"status": "ok"})) }),
        )
        .route(
            "/api/v1/session-lifecycle/events",
            get(|headers: HeaderMap| async move {
                if !authorized(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                let created = serde_json::json!({
                    "kind": "session_created",
                    "sessionId": REMOTE_SESSION,
                    "status": "running",
                    "agent": "codex",
                    "at": "2026-10-26T00:00:00Z",
                });
                let first = futures_util::stream::once(async move {
                    Ok::<_, Infallible>(
                        Event::default()
                            .event("lifecycle")
                            .id("standin-1")
                            .data(created.to_string()),
                    )
                });
                let frames = futures_util::StreamExt::chain(first, futures_util::stream::pending());
                Sse::new(frames).keep_alive(KeepAlive::default()).into_response()
            }),
        )
        .route(
            "/api/v1/sessions/:id/events",
            get(move |headers: HeaderMap, query: axum::extract::RawQuery| {
                let counters = events.clone();
                async move {
                    if !authorized(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    counters.events_queries.lock().unwrap().push(query.0);
                    counters.events_opened.fetch_add(1, Ordering::SeqCst);
                    counters.events_open.fetch_add(1, Ordering::SeqCst);
                    let guard = OpenGuard(counters.clone(), |c| &c.events_open);
                    let frames =
                        futures_util::stream::unfold((0u32, guard), |(n, guard)| async move {
                            if n > 0 {
                                futures_util::future::pending::<()>().await;
                            }
                            let frame = Event::default()
                                .event("session")
                                .id("1")
                                .data(r#"{"type":"status","status":"running"}"#);
                            Some((Ok::<_, Infallible>(frame), (n + 1, guard)))
                        });
                    Sse::new(frames).keep_alive(KeepAlive::default()).into_response()
                }
            }),
        )
        .route(
            "/api/v1/sessions/:id/pty",
            get(move |headers: HeaderMap| {
                let counters = pty.clone();
                async move {
                    if !authorized(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    counters.pty_opened.fetch_add(1, Ordering::SeqCst);
                    counters.pty_open.fetch_add(1, Ordering::SeqCst);
                    let guard = OpenGuard(counters.clone(), |c| &c.pty_open);
                    let frames =
                        futures_util::stream::unfold((0u32, guard), |(n, guard)| async move {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            guard.0.pty_frames.fetch_add(1, Ordering::SeqCst);
                            let frame = Event::default().event("pty").data(format!("chunk-{n}"));
                            Some((Ok::<_, Infallible>(frame), (n + 1, guard)))
                        });
                    Sse::new(frames).keep_alive(KeepAlive::default()).into_response()
                }
            }),
        )
}

/// Serve the stand-in on loopback, counting accepted connections.
fn start_stand_in(counters: Arc<StreamCounters>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = listen("127.0.0.1:0".parse().unwrap());
    let addr = listener.local_addr().expect("address");
    let app = stand_in(counters.clone());
    let task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            counters.accepted.fetch_add(1, Ordering::SeqCst);
            let service = hyper_util::service::TowerToHyperService::new(app.clone());
            connections.spawn(async move {
                let builder = hyper_util::server::conn::auto::Builder::new(
                    hyper_util::rt::TokioExecutor::new(),
                );
                let _ =
                    builder.serve_connection(hyper_util::rt::TokioIo::new(stream), service).await;
            });
        }
    });
    (addr, task)
}

/// One local consumer: a control-socket connection served by the real
/// connection loop with the broker.
fn connect_consumer(broker: &UpstreamBroker) -> (BoxedIpcStream, tokio::task::JoinHandle<()>) {
    let (client, server) = tokio::io::duplex(1 << 20);
    let broker = broker.clone();
    let served = tokio::spawn(async move {
        let _ = serve_daemon_control_socket(
            Arc::new(NullTaskManager),
            server,
            None,
            None,
            None,
            ControlPeer::anonymous(),
            Some(broker),
        )
        .await;
    });
    (Box::new(client), served)
}

/// Read frames until one of `stream`'s events arrives; returns the frames.
async fn until_event(
    consumer: &mut BoxedIpcStream,
    subscription: u64,
    stream: ElevatedStreamKind,
) -> Vec<ElevatedFrame> {
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (id, frame) = read_session_stream_frame(consumer).await.expect("a frame");
            assert_eq!(id, subscription);
            let done = matches!(&frame, ElevatedFrame::Event { stream: s, .. } if *s == stream);
            seen.push(frame);
            if done {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {stream:?} frame within 10 s; saw {seen:?}"));
    seen
}

/// The fine-grained event and PTY streams of a remote session are opened on
/// its server only while a local consumer is subscribed (through the control
/// socket's `SubscribeSessionEvents`), are shared by every consumer, and are
/// closed as soon as the last one leaves — whether it unsubscribes or its
/// connection dies. Everything rides the pool's one connection.
#[tokio::test(flavor = "current_thread")]
async fn test_adaptive_streaming_elevates_and_downgrades_on_demand() {
    let _log = TestLog::new("adaptive-streaming");
    let counters = Arc::new(StreamCounters::default());
    let (addr, server) = start_stand_in(counters.clone());
    let pool = ServerConnectionPool::new(pool_config(), Arc::new(CatalogOnlyResolver));
    pool.reconcile(&catalog(&format!("http://{addr}")));
    let broker = UpstreamBroker::with_config(pool.clone(), sync_config(), stream_config());
    eventually(
        Duration::from_secs(10),
        "the remote session in the index",
        || broker.index().server_of(REMOTE_SESSION).is_some(),
    )
    .await;

    // Coarse tracking only: no fine-grained stream without a consumer.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(counters.events_opened.load(Ordering::SeqCst), 0);
    assert_eq!(counters.pty_opened.load(Ordering::SeqCst), 0);
    assert_eq!(counters.pty_frames.load(Ordering::SeqCst), 0);

    // The first consumer elevates the session.
    let (mut first, first_served) = connect_consumer(&broker);
    let (first_id, server_name) =
        subscribe_session_events_on_stream(&mut first, 1, REMOTE_SESSION, "")
            .await
            .expect("subscribe");
    assert_eq!(server_name, "hub", "resolved through the index");
    let frames = until_event(&mut first, first_id, ElevatedStreamKind::Pty).await;
    assert!(
        matches!(
            frames[0],
            ElevatedFrame::Connected {
                resumed: false,
                pty: true
            }
        ),
        "{frames:?}"
    );

    // A second consumer shares the streams, starting from what was streamed.
    let (mut second, second_served) = connect_consumer(&broker);
    let (second_id, _) = subscribe_session_events_on_stream(&mut second, 1, REMOTE_SESSION, "hub")
        .await
        .expect("subscribe");
    let backlog = until_event(&mut second, second_id, ElevatedStreamKind::Events).await;
    assert!(
        matches!(backlog[0], ElevatedFrame::Connected { .. }),
        "{backlog:?}"
    );
    until_event(&mut second, second_id, ElevatedStreamKind::Pty).await;
    assert_eq!(broker.streams().subscriber_count("hub", REMOTE_SESSION), 2);
    assert_eq!(
        counters.events_opened.load(Ordering::SeqCst),
        1,
        "fanned out, not reopened"
    );
    assert_eq!(
        counters.pty_opened.load(Ordering::SeqCst),
        1,
        "fanned out, not reopened"
    );
    assert_eq!(counters.pty_open.load(Ordering::SeqCst), 1);

    // The first unsubscribes: the second still holds the elevation.
    assert!(
        unsubscribe_session_events_on_stream(&mut first, 2, first_id)
            .await
            .expect("unsubscribe")
    );
    assert_eq!(broker.streams().subscriber_count("hub", REMOTE_SESSION), 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(counters.pty_open.load(Ordering::SeqCst), 1);
    assert_eq!(counters.events_open.load(Ordering::SeqCst), 1);

    // The second consumer dies without unsubscribing: the streams close.
    drop(second);
    let left = Instant::now();
    eventually(
        Duration::from_secs(2),
        "the upstream streams closed",
        || {
            counters.pty_open.load(Ordering::SeqCst) == 0
                && counters.events_open.load(Ordering::SeqCst) == 0
        },
    )
    .await;
    let closed_after = left.elapsed();
    assert!(
        closed_after < Duration::from_secs(1),
        "closed after {closed_after:?}"
    );
    assert_eq!(broker.streams().subscriber_count("hub", REMOTE_SESSION), 0);
    assert!(broker.streams().elevations().is_empty());
    let served = counters.pty_frames.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        counters.pty_frames.load(Ordering::SeqCst),
        served,
        "no PTY frame is produced for nobody"
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), second_served).await;

    // A new consumer elevates again; the index is still reported.
    let snapshot = remote_sessions_on_stream(&mut first).await.expect("remote sessions");
    assert_eq!(snapshot.sessions.len(), 1);
    assert!(snapshot.elevations.is_empty());
    let (again, _) = subscribe_session_events_on_stream(&mut first, 3, REMOTE_SESSION, "")
        .await
        .expect("subscribe again");
    until_event(&mut first, again, ElevatedStreamKind::Pty).await;
    assert_eq!(counters.pty_opened.load(Ordering::SeqCst), 2);
    drop(first);
    eventually(Duration::from_secs(2), "closed again", || {
        counters.pty_open.load(Ordering::SeqCst) == 0
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_secs(5), first_served).await;

    assert_eq!(
        counters.accepted.load(Ordering::SeqCst),
        1,
        "the feed and every elevated stream ride the pool's one connection"
    );
    // An unknown session is refused, not elevated.
    let (mut third, _third_served) = connect_consumer(&broker);
    let refused = subscribe_session_events_on_stream(&mut third, 1, "no-such-session", "").await;
    assert!(refused.is_err_and(|e| e.contains("no connected server")));

    broker.shutdown();
    pool.shutdown();
    server.abort();
}

/// What fills a server connection's stream budget (2026-12-09: devices'
/// connections closed after the hub's 200-stream limit filled; the hub's own
/// logs cannot say with what). The daemon counts its long-lived streams on
/// each server by kind, in the server's status row: the lifecycle feed, and
/// an elevated session's event and PTY streams while a consumer holds it,
/// counted down when the last consumer goes, however it goes.
#[tokio::test(flavor = "current_thread")]
async fn the_status_row_counts_the_long_lived_streams_on_the_connection_by_kind() {
    let _log = TestLog::new("open-streams-by-kind");
    let counters = Arc::new(StreamCounters::default());
    let (addr, server) = start_stand_in(counters.clone());
    let pool = ServerConnectionPool::new(pool_config(), Arc::new(CatalogOnlyResolver));
    pool.reconcile(&catalog(&format!("http://{addr}")));
    let broker = UpstreamBroker::with_config(pool.clone(), sync_config(), stream_config());
    eventually(
        Duration::from_secs(10),
        "the remote session in the index",
        || broker.index().server_of(REMOTE_SESSION).is_some(),
    )
    .await;
    let open = |kind: &str| {
        pool.status_of("hub")
            .and_then(|status| status.open_streams.get(kind).copied())
            .unwrap_or(0)
    };
    eventually(Duration::from_secs(5), "the lifecycle feed counted", || {
        open("lifecycle_feed") == 1
    })
    .await;
    assert_eq!(open("elevated_events"), 0, "nothing elevated yet");

    let (mut consumer, served) = connect_consumer(&broker);
    let (id, _) = subscribe_session_events_on_stream(&mut consumer, 1, REMOTE_SESSION, "")
        .await
        .expect("subscribe");
    until_event(&mut consumer, id, ElevatedStreamKind::Pty).await;
    eventually(
        Duration::from_secs(5),
        "the elevation's two streams counted",
        || open("elevated_events") == 1 && open("elevated_pty") == 1,
    )
    .await;
    let row = serde_json::to_value(pool.status_of("hub").expect("pooled")).expect("a row");
    assert_eq!(row["open_streams"]["elevated_pty"], 1, "{row}");

    // The consumer goes without unsubscribing: both are counted down, and the
    // feed is still counted.
    drop(consumer);
    eventually(
        Duration::from_secs(5),
        "the elevation's streams counted down",
        || open("elevated_events") == 0 && open("elevated_pty") == 0,
    )
    .await;
    assert_eq!(open("lifecycle_feed"), 1);
    let _ = tokio::time::timeout(Duration::from_secs(5), served).await;

    broker.shutdown();
    pool.shutdown();
    server.abort();
}

/// hub-perf (0.6.18): an elevation opened without a cursor replayed the
/// session's whole history (3-4 M events of a long direct session, on every
/// `ah session view`). A new elevation asks the server for the session's
/// latest event id (`events/head`, an opaque `seq.sub` here) and opens the
/// events stream after it; against a server without that route it opens
/// from the start, as before.
#[tokio::test(flavor = "current_thread")]
async fn a_new_elevation_starts_after_the_sessions_latest_event() {
    let _log = TestLog::new("adaptive-streaming-head");
    for (head, expected) in [(Some("41.2"), Some("after=41.2")), (None, None)] {
        let counters = Arc::new(StreamCounters::default());
        *counters.head.lock().unwrap() = head.map(str::to_string);
        let (addr, server) = start_stand_in(counters.clone());
        let pool = ServerConnectionPool::new(pool_config(), Arc::new(CatalogOnlyResolver));
        pool.reconcile(&catalog(&format!("http://{addr}")));
        let broker = UpstreamBroker::with_config(pool.clone(), sync_config(), stream_config());
        eventually(
            Duration::from_secs(10),
            "the remote session in the index",
            || broker.index().server_of(REMOTE_SESSION).is_some(),
        )
        .await;
        let (mut consumer, served) = connect_consumer(&broker);
        let (id, _) = subscribe_session_events_on_stream(&mut consumer, 1, REMOTE_SESSION, "")
            .await
            .expect("subscribe");
        until_event(&mut consumer, id, ElevatedStreamKind::Events).await;
        assert_eq!(
            *counters.events_queries.lock().unwrap(),
            vec![expected.map(str::to_string)],
            "head {head:?}"
        );
        drop(consumer);
        let _ = tokio::time::timeout(Duration::from_secs(5), served).await;
        broker.shutdown();
        pool.shutdown();
        server.abort();
    }
}
