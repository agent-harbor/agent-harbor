// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Federated-Remote-Daemon M1: the local daemon's persistent upstream
//! connection pool (`ah_server::server_pool`) against a real HTTP server on
//! loopback.
//!
//! The upstream stand-in is an axum router served connection by connection
//! through hyper-util, so the test counts every TCP connection the server
//! *accepts*: "no new TCP connection" is measured where it happens, not
//! inferred from the client. It serves the three routes the pool uses — the
//! health probe, the tray-metrics event stream (authenticated, a frame every
//! 100 ms) — and an authenticated echo route standing in for any request a
//! local caller sends through the pool.
//!
//! Each test writes its full tracing output to its own log file and prints the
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
use ah_rest_server::tray_metrics::MultiServerAggregator;
use ah_server::server_pool::{
    BackoffPolicy, CatalogOnlyResolver, ConnectionState, FailureKind, PoolEvent,
    ServerConnectionPool, ServerConnectionStatus, ServerPoolConfig, parse_valid_catalog,
};
use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::{get, post};
use tokio::sync::broadcast;
use tokio::task::JoinSet;
use tokio::time::Instant;

const API_KEY: &str = "pool-fixture-key-7c1d";

// ---------------------------------------------------------------------------
// Per-test log
// ---------------------------------------------------------------------------

/// A per-test log file receiving the test's tracing output (the pool's own
/// logs included: the tests run on a current-thread runtime, so every task
/// logs through this thread's default subscriber). Prints its path and size
/// when the test panics.
struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-pool-{name}-{}-{}.log",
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
// Upstream stand-in
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocols {
    /// HTTP/1.1 and HTTP/2 with prior knowledge, like every `ah server`.
    Auto,
    /// HTTP/1.1 only.
    Http1Only,
}

/// How long the upstream keeps each connection it accepts.
#[derive(Clone)]
enum Lifetime {
    /// Until the client closes it or the upstream stops.
    Persistent,
    /// Closed by the upstream this long after it was accepted: long enough to
    /// serve the stream's response head (so the pool counts the server as
    /// online), far shorter than the pool's stability window.
    DropAfter(Duration),
    /// Kept like [`Self::Persistent`], but once `wedged` is set every request
    /// that arrives on the FIRST connection the upstream accepted waits
    /// forever. The connection itself stays healthy: hyper keeps answering
    /// its HTTP/2 PINGs. Later connections are served normally. This is the
    /// connection gpu-server-002's daemon held for 40 minutes on 2026-12-08:
    /// alive, answering nothing.
    WedgeFirst(Arc<std::sync::atomic::AtomicBool>),
}

#[derive(Default)]
struct Counters {
    accepted: AtomicUsize,
    /// Connections accepted and not yet closed by either side.
    open: AtomicUsize,
    streams: AtomicUsize,
    echoes: AtomicUsize,
    probes: AtomicUsize,
}

struct Upstream {
    addr: SocketAddr,
    counters: Arc<Counters>,
    accept: tokio::task::JoinHandle<()>,
    connections: Arc<Mutex<JoinSet<()>>>,
}

fn authorized(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == format!("ApiKey {API_KEY}"))
}

fn router(counters: Arc<Counters>) -> Router {
    let probes = counters.clone();
    let streams = counters.clone();
    let echoes = counters;
    Router::new()
        .route(
            "/api/v1/healthz",
            get(move || {
                probes.probes.fetch_add(1, Ordering::SeqCst);
                async { axum::Json(serde_json::json!({"status": "ok"})) }
            }),
        )
        .route(
            "/api/v1/metrics/tokens",
            get(move |headers: HeaderMap| {
                let streams = streams.clone();
                async move {
                    if !authorized(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    streams.streams.fetch_add(1, Ordering::SeqCst);
                    let frames = futures_util::stream::unfold(0u32, |n| async move {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        let frame = serde_json::json!({
                            "activeAgents": 3,
                            "tokensPerSec": 12.5,
                            "targetTokensPerSec": 100.0,
                            "scope": "fleet",
                        });
                        Some((
                            Ok::<_, Infallible>(Event::default().data(frame.to_string())),
                            n + 1,
                        ))
                    });
                    Sse::new(frames)
                        .keep_alive(KeepAlive::new().interval(Duration::from_millis(500)))
                        .into_response()
                }
            }),
        )
        .route(
            "/api/v1/echo",
            post(
                move |headers: HeaderMap, body: axum::Json<serde_json::Value>| {
                    let echoes = echoes.clone();
                    async move {
                        if !authorized(&headers) {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        let n = echoes.echoes.fetch_add(1, Ordering::SeqCst);
                        axum::Json(serde_json::json!({"n": n, "echo": body.0})).into_response()
                    }
                },
            ),
        )
}

impl Upstream {
    /// Serve on `addr` (port 0 for a fresh one), counting accepted connections.
    async fn start(addr: SocketAddr, protocols: Protocols) -> Self {
        Self::start_with(addr, protocols, Lifetime::Persistent).await
    }

    /// [`Self::start`], closing each accepted connection per `lifetime`.
    async fn start_with(addr: SocketAddr, protocols: Protocols, lifetime: Lifetime) -> Self {
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        // Rebinding the port of a stopped upstream must not fail on the
        // TIME_WAIT connections it closed.
        socket.set_reuseaddr(true).expect("SO_REUSEADDR");
        socket.bind(addr).expect("bind the upstream");
        let listener = socket.listen(64).expect("listen");
        let addr = listener.local_addr().expect("local addr");
        let counters = Arc::new(Counters::default());
        let connections = Arc::new(Mutex::new(JoinSet::new()));
        let app = router(counters.clone());
        let accept = {
            let counters = counters.clone();
            let connections = connections.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let nth = counters.accepted.fetch_add(1, Ordering::SeqCst) + 1;
                    counters.open.fetch_add(1, Ordering::SeqCst);
                    let app = match &lifetime {
                        Lifetime::WedgeFirst(wedged) if nth == 1 => {
                            let wedged = wedged.clone();
                            app.clone().layer(axum::middleware::from_fn(
                                move |request: axum::extract::Request,
                                      next: axum::middleware::Next| {
                                    let wedged = wedged.clone();
                                    async move {
                                        if wedged.load(Ordering::SeqCst) {
                                            std::future::pending::<()>().await;
                                        }
                                        next.run(request).await
                                    }
                                },
                            ))
                        }
                        _ => app.clone(),
                    };
                    let service = hyper_util::service::TowerToHyperService::new(app);
                    let lifetime = lifetime.clone();
                    let open = counters.clone();
                    connections.lock().unwrap().spawn(async move {
                        let mut builder = hyper_util::server::conn::auto::Builder::new(
                            hyper_util::rt::TokioExecutor::new(),
                        );
                        if protocols == Protocols::Http1Only {
                            builder = builder.http1_only();
                        }
                        let serve =
                            builder.serve_connection(hyper_util::rt::TokioIo::new(stream), service);
                        match lifetime {
                            Lifetime::Persistent | Lifetime::WedgeFirst(_) => {
                                let _ = serve.await;
                            }
                            // Dropping the connection future closes the
                            // socket mid-stream, as a server that crashes on
                            // every connect does.
                            Lifetime::DropAfter(after) => {
                                let _ = tokio::time::timeout(after, serve).await;
                            }
                        }
                        // The client closed the connection (or it broke).
                        open.open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            })
        };
        Self {
            addr,
            counters,
            accept,
            connections,
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn accepted(&self) -> usize {
        self.counters.accepted.load(Ordering::SeqCst)
    }

    fn open(&self) -> usize {
        self.counters.open.load(Ordering::SeqCst)
    }

    fn probes(&self) -> usize {
        self.counters.probes.load(Ordering::SeqCst)
    }

    /// Wait until the client has closed every connection it opened; panics
    /// after `timeout` with the number still open.
    async fn wait_until_closed(&self, timeout: Duration, what: &str) {
        let deadline = Instant::now() + timeout;
        while self.open() > 0 {
            assert!(
                Instant::now() < deadline,
                "{what}: {} connection(s) still open after {timeout:?}",
                self.open()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Stop listening and drop every open connection, as a crashed or
    /// restarting server does.
    async fn stop(self) {
        self.accept.abort();
        let _ = self.accept.await;
        let mut connections = std::mem::take(&mut *self.connections.lock().unwrap());
        connections.shutdown().await;
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn entry(url: &str, key: &str) -> ServerEntry {
    ServerEntry {
        fallback_urls: Vec::new(),
        url: url.to_string(),
        auth_mode: ServerAuthMode::ApiKey,
        api_key: Some(key.to_string()),
        api_key_file: None,
        user_id: None,
        enabled: true,
        ca_cert_file: None,
    }
}

fn catalog(name: &str, entry: ServerEntry) -> BTreeMap<String, ServerEntry> {
    BTreeMap::from([(name.to_string(), entry)])
}

fn test_config(backoff: BackoffPolicy) -> ServerPoolConfig {
    ServerPoolConfig {
        backoff,
        probe_interval: Duration::from_millis(200),
        probe_timeout: Duration::from_secs(2),
        stream_idle_timeout: Duration::from_secs(2),
        // Three stream frames (one per 100 ms) or two probe intervals.
        stability_window: Duration::from_millis(300),
        catalog_poll_interval: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    }
}

/// Wait for the first event `matches` accepts; panics after `timeout`.
async fn wait_for(
    events: &mut broadcast::Receiver<PoolEvent>,
    timeout: Duration,
    what: &str,
    matches: impl Fn(&PoolEvent) -> bool,
) -> PoolEvent {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(event)) if matches(&event) => return event,
            Ok(Ok(_)) => {}
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(broadcast::error::RecvError::Closed)) => panic!("pool events closed: {what}"),
            Err(_) => panic!("timed out after {timeout:?} waiting for {what}"),
        }
    }
}

fn presence(server: &'static str, online: bool) -> impl Fn(&PoolEvent) -> bool {
    move |event| matches!(event, PoolEvent::Presence { server: s, online: o } if s == server && *o == online)
}

async fn echo(pool: &ServerConnectionPool, n: usize) -> serde_json::Value {
    let client = pool.client("hub").expect("the server is online");
    client
        .post_json::<serde_json::Value, _>("/api/v1/echo", &serde_json::json!({ "request": n }))
        .await
        .expect("the echo request succeeds")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Many local requests — sequential and concurrent — plus the long-lived
/// stream and the periodic health probes all ride ONE accepted TCP connection,
/// authenticated with the catalog's key, and the stream's frames reach the
/// tray aggregator. The credential never reaches the log.
#[tokio::test(flavor = "current_thread")]
async fn test_server_connection_pool_maintains_single_persistent_connection() {
    let log = TestLog::new("single-connection");
    let upstream = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    log.note(format!("upstream at {}", upstream.url()));

    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy::default()),
        Arc::new(CatalogOnlyResolver),
    );
    let tray = MultiServerAggregator::new();
    pool.add_observer(Arc::new(tray.clone()));
    let mut events = pool.subscribe();
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online",
        presence("hub", true),
    )
    .await;

    let status = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(status.state, ConnectionState::Online);
    assert_eq!(status.protocol.as_deref(), Some("HTTP/2"), "{status:?}");
    assert!(status.stream, "{status:?}");
    assert_eq!(status.connects, 1);
    assert_eq!(
        upstream.accepted(),
        1,
        "the stream opened exactly one connection"
    );

    // Sequential requests from independent callers, each taking the pool's
    // client afresh, as a broker would per operation.
    for n in 0..20 {
        echo(&pool, n).await;
    }
    // Concurrent requests: HTTP/2 multiplexes them onto the same connection.
    let mut concurrent = JoinSet::new();
    for n in 20..40 {
        let pool = pool.clone();
        concurrent.spawn(async move { echo(&pool, n).await });
    }
    while let Some(result) = concurrent.join_next().await {
        result.expect("concurrent echo task");
    }
    // Let several probe intervals and stream frames pass on the same link.
    tokio::time::sleep(Duration::from_millis(900)).await;

    assert_eq!(
        upstream.accepted(),
        1,
        "40 requests, the stream and the probes reused the pooled connection"
    );
    assert_eq!(upstream.counters.echoes.load(Ordering::SeqCst), 40);
    assert!(
        upstream.counters.probes.load(Ordering::SeqCst) >= 2,
        "health probes ran"
    );
    assert_eq!(
        upstream.counters.streams.load(Ordering::SeqCst),
        1,
        "one long-lived stream"
    );
    let status = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(status.state, ConnectionState::Online);
    assert_eq!(status.connects, 1, "no reconnect happened");
    assert!(status.probe_rtt_ms.is_some(), "{status:?}");
    assert_eq!(
        status.open_streams.get("pool"),
        Some(&1),
        "the pool's own stream is counted on the connection: {status:?}"
    );

    // The stream feeds the desktop tray's per-server roll-up.
    let merged = tray.merge(
        "local",
        ah_rest_server::tray_metrics::TokenRateAggregator::new(100.0).snapshot(),
    );
    let hub = merged
        .executors
        .as_ref()
        .and_then(|executors| executors.iter().find(|e| e.device_name.starts_with("hub")))
        .expect("the tray lists the hub");
    assert!(hub.online);
    assert_eq!(hub.active_agents, 3);

    pool.shutdown();
    upstream.stop().await;
    assert!(
        !log.contents().contains(API_KEY),
        "the credential must never be logged"
    );
}

/// When the upstream goes away the pool reports the server offline, retries
/// on an exponential, jittered, capped schedule (each retry's measured gap
/// within the policy's bounds), and recovers on its own as soon as the server
/// is back on the same port — with the backoff reset.
#[tokio::test(flavor = "current_thread")]
async fn test_server_connection_pool_reconnects_with_backoff() {
    let log = TestLog::new("reconnect-backoff");
    let upstream = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let addr = upstream.addr;
    let policy = BackoffPolicy {
        initial: Duration::from_millis(150),
        max: Duration::from_millis(1200),
        jitter: 0.2,
    };
    let pool =
        ServerConnectionPool::new(test_config(policy.clone()), Arc::new(CatalogOnlyResolver));
    let mut events = pool.subscribe();
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online",
        presence("hub", true),
    )
    .await;

    let stopped_at = Instant::now();
    upstream.stop().await;
    log.note("upstream stopped");
    wait_for(
        &mut events,
        Duration::from_secs(3),
        "hub offline",
        presence("hub", false),
    )
    .await;
    let detected = stopped_at.elapsed();
    log.note(format!("offline detected after {detected:?}"));
    assert!(
        detected < Duration::from_secs(3),
        "drop detected in {detected:?}"
    );

    // Record the retry schedule while the server is down: each
    // `RetryScheduled` is followed by the `Attempt` it scheduled.
    let outage = Duration::from_millis(4500);
    let deadline = Instant::now() + outage;
    let mut scheduled: Vec<(u32, Duration, Instant)> = Vec::new();
    let mut gaps: Vec<(u32, Duration, Duration)> = Vec::new();
    while let Ok(Ok(event)) = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        events.recv(),
    )
    .await
    {
        let now = Instant::now();
        match event {
            PoolEvent::RetryScheduled { attempt, delay, .. } => {
                scheduled.push((attempt, delay, now))
            }
            PoolEvent::Attempt { attempt, .. } => {
                if let Some((scheduled_attempt, delay, at)) = scheduled.last().copied() {
                    if attempt == scheduled_attempt + 1 {
                        gaps.push((scheduled_attempt, delay, now - at));
                    }
                }
            }
            _ => {}
        }
    }
    log.note(format!("retry schedule: {scheduled:?}"));
    log.note(format!("measured gaps: {gaps:?}"));

    assert!(
        scheduled.len() >= 4,
        "at least four retries in {outage:?}: {scheduled:?}"
    );
    // The attempts count up from one: the first retry after a drop waits the
    // initial delay, not a delay inherited from before the connection.
    for (index, (attempt, delay, _)) in scheduled.iter().enumerate() {
        assert_eq!(*attempt, index as u32 + 1, "{scheduled:?}");
        let (low, high) = policy.bounds(*attempt);
        assert!(
            *delay >= low && *delay <= high,
            "retry {attempt}: {delay:?} outside {low:?}..={high:?}"
        );
        assert!(*delay <= policy.max, "capped: {delay:?}");
    }
    // The schedule grows: the last delay is well above the first.
    let first = scheduled.first().unwrap().1;
    let last = scheduled.last().unwrap().1;
    assert!(
        last >= first * 3,
        "exponential growth: {first:?} .. {last:?}"
    );
    // And the pool really waited: every measured gap is at least the scheduled
    // delay, and at most the delay plus scheduling slack on a loaded host.
    let slack = Duration::from_millis(750);
    assert!(gaps.len() >= 3, "{gaps:?}");
    for (attempt, delay, gap) in &gaps {
        assert!(
            *gap + Duration::from_millis(5) >= *delay,
            "retry {attempt} ran after {gap:?}, before its {delay:?} delay"
        );
        assert!(
            *gap <= *delay + slack,
            "retry {attempt} ran after {gap:?} (delay {delay:?})"
        );
    }

    let offline = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(offline.state, ConnectionState::Offline);
    assert!(offline.consecutive_failures >= 4, "{offline:?}");
    assert!(offline.next_retry_ms.is_some(), "{offline:?}");
    // The one address refuses: with no fallback, every address has refused
    // (Self-Hosted-Fleet.md §3.10, "Typed outcome").
    assert!(matches!(
        offline.last_failure,
        Some(FailureKind::AllAddressesRefused | FailureKind::Protocol)
    ));
    assert!(
        pool.client("hub").is_none(),
        "no client is handed out while offline"
    );

    // Restart on the same port; the pool recovers by itself within one
    // capped retry.
    let restarted = Upstream::start(addr, Protocols::Auto).await;
    assert_eq!(restarted.addr, addr);
    log.note("upstream restarted");
    let restarted_at = Instant::now();
    wait_for(
        &mut events,
        policy.max.mul_f64(1.0 + policy.jitter) + Duration::from_secs(3),
        "hub online again",
        presence("hub", true),
    )
    .await;
    log.note(format!("recovered after {:?}", restarted_at.elapsed()));

    let online = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(online.state, ConnectionState::Online);
    assert_eq!(online.connects, 2);
    assert!(
        online.consecutive_failures >= 4,
        "connecting alone does not reset the backoff: {online:?}"
    );
    assert_eq!(online.next_retry_ms, None);
    // Staying up for the stability window does.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = pool.status_of("hub").expect("hub is pooled");
        if status.consecutive_failures == 0 {
            assert_eq!(status.state, ConnectionState::Online, "{status:?}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a stable connection resets the backoff: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    echo(&pool, 1).await;
    echo(&pool, 2).await;
    assert_eq!(
        restarted.accepted(),
        1,
        "the recovered connection is pooled again"
    );

    pool.shutdown();
    restarted.stop().await;
    assert!(!log.contents().contains(API_KEY));
}

/// A server that accepts every connection, serves the stream's response head
/// and then drops the connection at once never stays up for the stability
/// window, so connecting to it does not reset the backoff: the retry number
/// keeps counting up and the delays keep doubling to the cap, instead of
/// every retry waiting the initial delay (a reconnect about once per initial
/// delay, forever).
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_keeps_backing_off_from_a_server_that_drops_every_connection() {
    let log = TestLog::new("drop-every-connection");
    let upstream = Upstream::start_with(
        "127.0.0.1:0".parse().unwrap(),
        Protocols::Auto,
        Lifetime::DropAfter(Duration::from_millis(100)),
    )
    .await;
    let policy = BackoffPolicy {
        initial: Duration::from_millis(100),
        max: Duration::from_millis(800),
        jitter: 0.2,
    };
    let config = test_config(policy.clone());
    // Each connection lives 100 ms; the window must be longer for the test to
    // mean anything.
    assert!(config.stability_window >= Duration::from_millis(300));
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let mut events = pool.subscribe();
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));

    // Record the schedule: retries, the attempts they scheduled, and every
    // time the server came online in between.
    let window = Duration::from_millis(4500);
    let deadline = Instant::now() + window;
    let mut onlines = 0usize;
    let mut scheduled: Vec<(u32, Duration, Instant)> = Vec::new();
    let mut gaps: Vec<(u32, Duration, Duration)> = Vec::new();
    while let Ok(Ok(event)) = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        events.recv(),
    )
    .await
    {
        let now = Instant::now();
        match event {
            PoolEvent::Presence { online: true, .. } => onlines += 1,
            PoolEvent::RetryScheduled { attempt, delay, .. } => {
                scheduled.push((attempt, delay, now))
            }
            PoolEvent::Attempt { attempt, .. } => {
                if let Some((scheduled_attempt, delay, at)) = scheduled.last().copied() {
                    if attempt == scheduled_attempt + 1 {
                        gaps.push((scheduled_attempt, delay, now - at));
                    }
                }
            }
            _ => {}
        }
    }
    let status = pool.status_of("hub").expect("hub is pooled");
    log.note(format!("onlines: {onlines}; status: {status:?}"));
    log.note(format!("retry schedule: {scheduled:?}"));
    log.note(format!("measured gaps: {gaps:?}"));

    // Non-vacuity: the server really came online again and again (over new
    // TCP connections), so these are drops of live connections, not failed
    // connects.
    assert!(onlines >= 4, "came online {onlines} times: {status:?}");
    assert!(status.connects >= 4, "{status:?}");
    assert!(upstream.accepted() >= 4, "{} accepted", upstream.accepted());
    assert!(
        scheduled.len() >= 5,
        "five retries in {window:?}: {scheduled:?}"
    );

    // The retry number counts every drop since the pool started: a connect
    // that did not last the stability window resets nothing.
    for (index, (attempt, delay, _)) in scheduled.iter().enumerate() {
        assert_eq!(
            *attempt,
            index as u32 + 1,
            "a short-lived connection reset the backoff: {scheduled:?}"
        );
        let (low, high) = policy.bounds(*attempt);
        assert!(
            *delay >= low && *delay <= high,
            "retry {attempt}: {delay:?} outside {low:?}..={high:?}"
        );
    }
    // The delays grow until they reach the cap, then stay there.
    for pair in scheduled.windows(2) {
        let (earlier, later) = (pair[0], pair[1]);
        if policy.base_delay(earlier.0) < policy.max {
            assert!(
                later.1 > earlier.1,
                "retry {} ({:?}) not longer than retry {} ({:?})",
                later.0,
                later.1,
                earlier.0,
                earlier.1
            );
        }
    }
    let capped_low = policy.max.mul_f64(1.0 - policy.jitter);
    let last = scheduled.last().unwrap();
    assert_eq!(
        policy.base_delay(last.0),
        policy.max,
        "the schedule reached the cap: {scheduled:?}"
    );
    assert!(last.1 >= capped_low, "{scheduled:?}");
    // And the pool really waited that long between connects.
    assert!(gaps.len() >= 4, "{gaps:?}");
    for (attempt, delay, gap) in &gaps {
        assert!(
            *gap + Duration::from_millis(5) >= *delay,
            "retry {attempt} ran after {gap:?}, before its {delay:?} delay"
        );
    }
    let capped_gaps: Vec<_> = gaps
        .iter()
        .filter(|(attempt, _, _)| policy.base_delay(*attempt) == policy.max)
        .collect();
    assert!(!capped_gaps.is_empty(), "a retry at the cap ran: {gaps:?}");
    for (attempt, _, gap) in capped_gaps {
        assert!(
            *gap >= capped_low,
            "retry {attempt} at the cap ran after only {gap:?}"
        );
    }
    assert!(
        status.consecutive_failures as usize >= scheduled.len(),
        "{status:?}"
    );

    pool.shutdown();
    upstream.stop().await;
    assert!(!log.contents().contains(API_KEY));
}

/// A server that speaks only HTTP/1.1 refuses HTTP/2 with prior knowledge; the
/// pool falls back to HTTP/1.1 keep-alive for it. The stream then holds one
/// connection and every request reuses one more: request traffic opens no
/// further connection.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_falls_back_to_http1_keep_alive() {
    let log = TestLog::new("http1-fallback");
    let upstream = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Http1Only).await;
    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy::default()),
        Arc::new(CatalogOnlyResolver),
    );
    let mut events = pool.subscribe();
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online",
        presence("hub", true),
    )
    .await;
    let status = pool.status_of("hub").unwrap();
    assert_eq!(status.protocol.as_deref(), Some("HTTP/1.1"), "{status:?}");
    assert_eq!(status.connects, 1);
    // The refused HTTP/2 attempt, then the stream's connection.
    assert_eq!(upstream.accepted(), 2);

    for n in 0..10 {
        echo(&pool, n).await;
    }
    let after_first_batch = upstream.accepted();
    assert_eq!(
        after_first_batch, 3,
        "requests share one keep-alive connection"
    );
    for n in 10..30 {
        echo(&pool, n).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        upstream.accepted(),
        after_first_batch,
        "no further connection"
    );
    assert_eq!(pool.status_of("hub").unwrap().connects, 1);
    log.note(format!("accepted {}", upstream.accepted()));

    pool.shutdown();
    upstream.stop().await;
}

/// The pool follows the catalog file: disabling an entry disconnects it,
/// enabling it reconnects, a changed URL moves the connection, and removing
/// the entry drops it — without anyone calling `reconcile` by hand.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_follows_catalog_changes() {
    let log = TestLog::new("catalog-changes");
    let first = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let second = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let write = |url: &str, enabled: bool| {
        let body = format!(
            "[servers.hub]\nurl = \"{url}\"\nauth_mode = \"api_key\"\napi_key = \"{API_KEY}\"\nenabled = {enabled}\n"
        );
        std::fs::write(&path, body).unwrap();
    };
    write(&first.url(), true);

    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy::default()),
        Arc::new(CatalogOnlyResolver),
    );
    let tray = MultiServerAggregator::new();
    pool.add_observer(Arc::new(tray.clone()));
    let mut events = pool.subscribe();
    pool.watch_catalog_file(path.clone());
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online",
        presence("hub", true),
    )
    .await;
    assert!(tray.has_servers());

    write(&first.url(), false);
    wait_for(
        &mut events,
        Duration::from_secs(5),
        "hub removed",
        |e| matches!(e, PoolEvent::Removed { server } if server == "hub"),
    )
    .await;
    assert!(pool.status().is_empty());
    assert!(!tray.has_servers(), "a disabled server leaves the tray");

    write(&first.url(), true);
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online again",
        presence("hub", true),
    )
    .await;
    assert_eq!(first.accepted(), 2);

    write(&second.url(), true);
    wait_for(
        &mut events,
        Duration::from_secs(5),
        "old connection removed",
        |e| matches!(e, PoolEvent::Removed { server } if server == "hub"),
    )
    .await;
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online at its new URL",
        presence("hub", true),
    )
    .await;
    assert_eq!(pool.status_of("hub").unwrap().url, second.url());
    assert_eq!(second.accepted(), 1);

    std::fs::remove_file(&path).unwrap();
    wait_for(
        &mut events,
        Duration::from_secs(5),
        "hub removed with the file",
        |e| matches!(e, PoolEvent::Removed { server } if server == "hub"),
    )
    .await;
    assert!(pool.status().is_empty());
    log.note("catalog followed");

    pool.shutdown();
    first.stop().await;
    second.stop().await;
}

/// A refused credential leaves the server offline as `rejected`, keeps
/// retrying on the capped schedule, and never puts the key in the status or
/// the log.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_reports_a_rejected_credential_without_revealing_it() {
    let log = TestLog::new("rejected-credential");
    let upstream = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let wrong_key = "wrong-fixture-key-91ab";
    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(400),
            jitter: 0.2,
        }),
        Arc::new(CatalogOnlyResolver),
    );
    let mut events = pool.subscribe();
    pool.reconcile(&catalog("hub", entry(&upstream.url(), wrong_key)));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub offline",
        presence("hub", false),
    )
    .await;
    wait_for(
        &mut events,
        Duration::from_secs(5),
        "a second retry",
        |e| matches!(e, PoolEvent::RetryScheduled { attempt, .. } if *attempt >= 2),
    )
    .await;

    let status = pool.status_of("hub").unwrap();
    assert_eq!(status.state, ConnectionState::Offline);
    assert_eq!(
        status.last_failure,
        Some(FailureKind::Rejected),
        "{status:?}"
    );
    let rendered = serde_json::to_string(&status).unwrap();
    assert!(!rendered.contains(wrong_key), "{rendered}");
    assert!(!log.contents().contains(wrong_key));
    assert_eq!(upstream.counters.streams.load(Ordering::SeqCst), 0);

    pool.shutdown();
    upstream.stop().await;
}

/// Asserts that no probe reaches `upstream` over several probe intervals and
/// that no connection is reopened meanwhile.
async fn assert_no_more_probes(upstream: &Upstream, probe_interval: Duration, what: &str) {
    let before = upstream.probes();
    tokio::time::sleep(probe_interval * 4).await;
    assert_eq!(upstream.probes(), before, "{what}: probes kept running");
    assert_eq!(upstream.open(), 0, "{what}: a connection was reopened");
}

/// A server leaving the pool takes its connection with it: removing it from
/// the catalog, shutting the pool down and dropping the last pool handle each
/// close the upstream connection and stop the health probes, so no task keeps
/// talking to a server the daemon no longer serves.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_closes_the_connection_when_a_server_leaves() {
    let log = TestLog::new("cleanup");
    let upstream = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let config = test_config(BackoffPolicy::default());
    let probe_interval = config.probe_interval;
    let pool = ServerConnectionPool::new(config, Arc::new(CatalogOnlyResolver));
    let mut events = pool.subscribe();

    // 1. Removed from the catalog (what disabling an entry amounts to).
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online",
        presence("hub", true),
    )
    .await;
    assert_eq!(upstream.open(), 1);
    pool.reconcile(&BTreeMap::new());
    upstream.wait_until_closed(Duration::from_secs(3), "after removal").await;
    assert_no_more_probes(&upstream, probe_interval, "after removal").await;

    // 2. The pool shut down (the daemon stopping).
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online again",
        presence("hub", true),
    )
    .await;
    assert_eq!(upstream.open(), 1);
    pool.shutdown();
    assert!(pool.status().is_empty());
    upstream.wait_until_closed(Duration::from_secs(3), "after shutdown").await;
    assert_no_more_probes(&upstream, probe_interval, "after shutdown").await;

    // 3. The last handle dropped, with the catalog watch running.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[servers.hub]\nurl = \"{}\"\nauth_mode = \"api_key\"\napi_key = \"{API_KEY}\"\n",
            upstream.url()
        ),
    )
    .unwrap();
    pool.watch_catalog_file(path);
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online via the file",
        presence("hub", true),
    )
    .await;
    assert_eq!(upstream.open(), 1);
    drop(pool);
    upstream.wait_until_closed(Duration::from_secs(3), "after drop").await;
    assert_no_more_probes(&upstream, probe_interval, "after drop").await;

    assert_eq!(upstream.accepted(), 3, "one connection per online period");
    log.note("every exit path closed the connection");
    upstream.stop().await;
    assert!(!log.contents().contains(API_KEY));
}

// ---------------------------------------------------------------------------
// Address fallback (Self-Hosted-Fleet.md §3.10)
// ---------------------------------------------------------------------------
//
// Mocks: none. Every address is a real loopback socket. A refusing address is a
// port with no listener, so the kernel refuses the connection. A stalled address
// is a real listener that accepts TCP and never answers, which only the attempt
// cap or the connect deadline can end. The upstreams are the same real servers
// the tests above use.

/// A loopback address with no listener behind it: a connection is refused.
/// A connection that stays alive but answers nothing (it keeps answering
/// HTTP/2 PINGs, so no keep-alive closes it) must not hold the server
/// offline: gpu-server-002's daemon probed the hub over one such connection
/// for 40 minutes (05:03-05:43Z, 2026-12-09) and came back 6 s after the hub
/// closed it. Once a probe times out, the pool dials a fresh connection,
/// which the server serves, and the server is online again within 60 s.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_leaves_a_connection_that_answers_nothing() {
    let log = TestLog::new("wedged-connection");
    let wedged = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let upstream = Upstream::start_with(
        "127.0.0.1:0".parse().unwrap(),
        Protocols::Auto,
        Lifetime::WedgeFirst(wedged.clone()),
    )
    .await;
    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(500),
            ..BackoffPolicy::default()
        }),
        Arc::new(CatalogOnlyResolver),
    );
    let mut events = pool.subscribe();
    pool.reconcile(&catalog("hub", entry(&upstream.url(), API_KEY)));
    wait_for(
        &mut events,
        Duration::from_secs(30),
        "online",
        presence("hub", true),
    )
    .await;
    assert_eq!(upstream.accepted(), 1, "precondition: one connection");

    wedged.store(true, Ordering::SeqCst);
    log.note("the first connection now answers nothing");
    wait_for(
        &mut events,
        Duration::from_secs(30),
        "offline",
        presence("hub", false),
    )
    .await;
    let wedged_at = Instant::now();
    wait_for(
        &mut events,
        Duration::from_secs(60),
        "online again over a fresh connection",
        presence("hub", true),
    )
    .await;
    log.note(format!(
        "online again {:?} after going offline; connections accepted: {}",
        wedged_at.elapsed(),
        upstream.accepted()
    ));
    assert!(
        upstream.accepted() >= 2,
        "the pool came back over a new connection, not the wedged one"
    );
    let reply = echo(&pool, 1).await;
    assert_eq!(
        reply["echo"]["request"], 1,
        "requests are answered again: {reply}"
    );
    pool.shutdown();
    upstream.stop().await;
}

fn refusing_addr() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    addr
}

/// A loopback listener that accepts connections and never answers them. The
/// accepted sockets are held open so the peer stalls rather than resets.
fn stalled_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("local addr"));
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream);
        }
    });
    url
}

/// Poll the pool's status of `hub` until `ready` accepts it; panics after
/// `timeout`.
async fn wait_for_status(
    pool: &ServerConnectionPool,
    timeout: Duration,
    what: &str,
    ready: impl Fn(&ServerConnectionStatus) -> bool,
) -> ServerConnectionStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = pool.status_of("hub").filter(|status| ready(status)) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}: {:?}",
            pool.status_of("hub")
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn with_fallbacks(mut entry: ServerEntry, fallbacks: &[String]) -> ServerEntry {
    entry.fallback_urls = fallbacks.to_vec();
    entry
}

/// A dead primary (connection refused) and a live fallback: the pool connects
/// through the fallback, serves requests through it, and stays on it, without
/// reconnecting, while the primary is not re-probed yet.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_connects_through_a_fallback_when_the_primary_refuses() {
    let log = TestLog::new("fallback-connect");
    let fallback = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let primary = format!("http://{}", refusing_addr());
    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy::default()),
        Arc::new(CatalogOnlyResolver),
    );
    let mut events = pool.subscribe();
    pool.reconcile(&catalog(
        "hub",
        with_fallbacks(entry(&primary, API_KEY), &[fallback.url()]),
    ));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online through the fallback",
        presence("hub", true),
    )
    .await;

    let status = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(status.state, ConnectionState::Online, "{status:?}");
    assert_eq!(status.address_index, 1, "{status:?}");
    assert_eq!(status.connects, 1);
    assert_eq!(fallback.accepted(), 1, "the stream opened on the fallback");
    assert_eq!(echo(&pool, 0).await["n"], 0, "requests succeed through it");

    // Several probe intervals later the fallback still serves, on the same
    // connection: the re-probe interval (60 s by default) has not passed.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let status = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(status.address_index, 1, "{status:?}");
    assert_eq!(status.connects, 1, "no reconnect happened");
    assert_eq!(fallback.accepted(), 1, "the pooled connection was reused");
    assert!(status.probe_rtt_ms.is_some(), "{status:?}");

    pool.shutdown();
    fallback.stop().await;
    assert!(!log.contents().contains(API_KEY));
}

/// A proxy in front of `target` that accepts connections at once but holds
/// every byte the target sends back for `first_bytes_after`. The primary is
/// reachable and connected, and only its response headers are slow.
fn slow_answering_url(target: SocketAddr, first_bytes_after: Duration) -> String {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    std_listener.set_nonblocking(true).expect("non-blocking");
    let url = format!("http://{}", std_listener.local_addr().expect("local addr"));
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(std_listener).expect("listener");
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                    return;
                };
                let (mut client_read, mut client_write) = client.split();
                let (mut upstream_read, mut upstream_write) = upstream.split();
                let to_upstream = tokio::io::copy(&mut client_read, &mut upstream_write);
                let to_client = async {
                    tokio::time::sleep(first_bytes_after).await;
                    tokio::io::copy(&mut upstream_read, &mut client_write).await
                };
                let _ = tokio::join!(to_upstream, to_client);
            });
        }
    });
    url
}

/// The per-address cap bounds connection establishment only. A primary that
/// accepts the connection and answers its headers after 600 ms, longer than the
/// 200 ms cap and shorter than the 3 s deadline, is still the server's answer:
/// the pool connects there and does not fail over to the healthy fallback.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_waits_for_a_connected_primary_within_the_deadline() {
    let log = TestLog::new("fallback-slow-headers");
    let primary = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let slow_primary = slow_answering_url(primary.addr, Duration::from_millis(600));
    let fallback = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let pool = ServerConnectionPool::new(
        ServerPoolConfig {
            address_attempt_cap: Duration::from_millis(200),
            connect_deadline: Duration::from_secs(3),
            ..test_config(BackoffPolicy::default())
        },
        Arc::new(CatalogOnlyResolver),
    );
    let mut events = pool.subscribe();
    pool.reconcile(&catalog(
        "hub",
        with_fallbacks(entry(&slow_primary, API_KEY), &[fallback.url()]),
    ));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online through the slow primary",
        presence("hub", true),
    )
    .await;

    let status = pool.status_of("hub").expect("hub is pooled");
    assert_eq!(status.state, ConnectionState::Online, "{status:?}");
    assert_eq!(status.address_index, 0, "{status:?}");
    assert_eq!(status.last_failure, None, "{status:?}");
    assert!(primary.counters.streams.load(Ordering::SeqCst) >= 1);
    assert_eq!(fallback.accepted(), 0, "the fallback was never contacted");

    pool.shutdown();
    primary.stop().await;
    fallback.stop().await;
    assert!(!log.contents().contains(API_KEY));
}

/// While the fallback serves, the primary is re-probed once the re-probe
/// interval has passed. When the primary answers again, the pool reconnects
/// there. The server stays online throughout: no presence change is published
/// and no new connect is counted.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_returns_to_the_primary_once_its_reprobe_answers() {
    let log = TestLog::new("fallback-reprobe");
    let primary_addr = refusing_addr();
    let fallback = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let pool = ServerConnectionPool::new(
        ServerPoolConfig {
            reprobe_interval: Duration::from_millis(300),
            ..test_config(BackoffPolicy::default())
        },
        Arc::new(CatalogOnlyResolver),
    );
    let mut events = pool.subscribe();
    pool.reconcile(&catalog(
        "hub",
        with_fallbacks(
            entry(&format!("http://{primary_addr}"), API_KEY),
            &[fallback.url()],
        ),
    ));
    wait_for(
        &mut events,
        Duration::from_secs(10),
        "hub online through the fallback",
        presence("hub", true),
    )
    .await;
    assert_eq!(pool.status_of("hub").expect("pooled").address_index, 1);

    // The primary comes back on its own address; the next re-probe finds it.
    let primary = Upstream::start(primary_addr, Protocols::Auto).await;
    let status = wait_for_status(
        &pool,
        Duration::from_secs(10),
        "the connection to return to the primary",
        |status| status.address_index == 0,
    )
    .await;
    assert_eq!(status.state, ConnectionState::Online, "{status:?}");
    assert_eq!(status.connects, 1, "a switch is not a new connect");
    assert!(primary.counters.streams.load(Ordering::SeqCst) >= 1);

    let mut went_offline = false;
    while let Ok(event) = events.try_recv() {
        if matches!(event, PoolEvent::Presence { online: false, .. }) {
            went_offline = true;
        }
    }
    assert!(!went_offline, "the server stayed online through the switch");

    // Once back on the primary it stays there, while the fallback is idle.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(pool.status_of("hub").expect("pooled").address_index, 0);

    pool.shutdown();
    primary.stop().await;
    fallback.stop().await;
    assert!(!log.contents().contains(API_KEY));
}

/// A `401` from the primary is the server's answer: the pool reports it as a
/// rejected credential and does not present the credential to the fallback.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_does_not_retry_a_refused_credential_through_a_fallback() {
    let log = TestLog::new("fallback-refusal");
    let wrong_key = "wrong-entry-key-5d2e";
    let primary = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let fallback = Upstream::start("127.0.0.1:0".parse().unwrap(), Protocols::Auto).await;
    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(400),
            jitter: 0.2,
        }),
        Arc::new(CatalogOnlyResolver),
    );
    pool.reconcile(&catalog(
        "hub",
        with_fallbacks(entry(&primary.url(), wrong_key), &[fallback.url()]),
    ));
    let status = wait_for_status(
        &pool,
        Duration::from_secs(10),
        "the primary to refuse the credential",
        |status| status.last_failure == Some(FailureKind::Rejected),
    )
    .await;
    // Several retries later, the fallback has still never been contacted.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(status.state, ConnectionState::Offline, "{status:?}");
    assert_eq!(fallback.accepted(), 0, "the fallback was never contacted");
    assert_eq!(fallback.counters.streams.load(Ordering::SeqCst), 0);
    assert_eq!(primary.counters.streams.load(Ordering::SeqCst), 0);
    let rendered = serde_json::to_string(&pool.status()).expect("status serializes");
    assert!(!rendered.contains(wrong_key), "{rendered}");
    assert!(!log.contents().contains(wrong_key));

    pool.shutdown();
    primary.stop().await;
    fallback.stop().await;
}

/// Every address refusing before the deadline is `AllAddressesRefused`.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_reports_every_address_refusing_as_such() {
    let _log = TestLog::new("fallback-all-refused");
    let pool = ServerConnectionPool::new(
        test_config(BackoffPolicy::default()),
        Arc::new(CatalogOnlyResolver),
    );
    pool.reconcile(&catalog(
        "hub",
        with_fallbacks(
            entry(&format!("http://{}", refusing_addr()), API_KEY),
            &[format!("http://{}", refusing_addr())],
        ),
    ));
    let status = wait_for_status(
        &pool,
        Duration::from_secs(10),
        "every address to refuse",
        |status| status.last_failure == Some(FailureKind::AllAddressesRefused),
    )
    .await;
    assert_eq!(status.state, ConnectionState::Offline, "{status:?}");
    pool.shutdown();
}

/// A stalled address (it accepts the TCP connection and never answers) with a
/// connect deadline: the wait for response headers is bounded by the deadline,
/// which runs out, and the outcome is `DeadlineExhausted`, not
/// `AllAddressesRefused`. The connection itself was made, so this is not a
/// connect failure.
#[tokio::test(flavor = "current_thread")]
async fn server_connection_pool_reports_an_exhausted_deadline_as_such() {
    let _log = TestLog::new("fallback-deadline");
    let pool = ServerConnectionPool::new(
        ServerPoolConfig {
            connect_deadline: Duration::from_millis(500),
            ..test_config(BackoffPolicy::default())
        },
        Arc::new(CatalogOnlyResolver),
    );
    pool.reconcile(&catalog("hub", entry(&stalled_url(), API_KEY)));
    let status = wait_for_status(
        &pool,
        Duration::from_secs(10),
        "the deadline to run out",
        |status| status.last_failure == Some(FailureKind::DeadlineExhausted),
    )
    .await;
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("connect deadline")),
        "{status:?}"
    );
    pool.shutdown();
}

/// A fallback with another scheme is refused when the catalog loads, so the
/// entry is skipped and never connects. A fallback that shares the scheme,
/// port and path loads.
#[test]
fn a_mixed_scheme_fallback_is_refused_at_load() {
    let body = "\
[servers.mixed]
url = \"http://127.0.0.1:39001\"
fallback_urls = [\"https://127.0.0.1:39002\"]
auth_mode = \"header\"

[servers.same]
url = \"http://127.0.0.1:39003\"
fallback_urls = [\"http://127.0.0.2:39003\"]
auth_mode = \"header\"
";
    let catalog = parse_valid_catalog(body).expect("the document parses");
    assert_eq!(catalog.keys().collect::<Vec<_>>(), vec!["same"]);
}
