// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An upstream stand-in for the lifecycle sync's resync tests (agent-harbor
//! #674, `ah_server::lifecycle_sync`), shared by `lifecycle_resync_resume`
//! and `lifecycle_resync_gate`.
//!
//! It serves the lifecycle feed (a `resync` without a cursor, `caught_up`
//! with one), a paged session list of real sessions, and the health probe,
//! and can hang one page, hang the probe, and cut every connection the way a
//! stalled server's HTTP/2 keep-alive timeout does. It records every page
//! asked for and every feed opened, so a test can say exactly where a
//! resync resumed.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_rest_api_contract::{
    FilterQuery, SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT, SESSION_LIFECYCLE_RESYNC_SSE_EVENT,
    Session, SessionLifecycleCaughtUp, SessionLifecycleResync, SessionLifecycleResyncReason,
    SessionListResponse,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_server::lifecycle_sync::{LifecycleSync, LifecycleSyncConfig};
use ah_server::server_pool::{
    BackoffPolicy, CatalogOnlyResolver, ServerConnectionPool, ServerPoolConfig,
};
use ah_server::session_index::RemoteSessionIndex;
use axum::Router;
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use tokio::task::JoinSet;
use tokio::time::Instant;

pub const API_KEY: &str = "frd-674-fixture-key-9c1d";
/// The feed position the stand-in's `resync` frame names.
pub const RESYNC_CURSOR: &str = "standin1-0";
/// Sessions per page; the stand-in holds three pages of them.
pub const PAGE_SIZE: u32 = 3;
pub const SESSIONS: usize = 6;

// ---------------------------------------------------------------------------
// Per-test log
// ---------------------------------------------------------------------------

pub struct TestLog {
    path: PathBuf,
    _guard: tracing::subscriber::DefaultGuard,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-server-frd-674-{name}-{}-{}.log",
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

// ---------------------------------------------------------------------------
// Configuration and helpers
// ---------------------------------------------------------------------------

pub fn entry(url: &str) -> ServerEntry {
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

pub fn pool_config() -> ServerPoolConfig {
    ServerPoolConfig {
        backoff: BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(400),
            jitter: 0.2,
        },
        probe_interval: Duration::from_millis(200),
        probe_timeout: Duration::from_millis(400),
        stream_idle_timeout: Duration::from_secs(5),
        stability_window: Duration::from_millis(300),
        catalog_poll_interval: Duration::from_millis(100),
        ..ServerPoolConfig::default()
    }
}

/// The least a retried page waits: far below the default resync backoff's
/// first delay (5 s ± 50 %), far above the feed's `retry_delay` below, which
/// is all a dropped resync used to wait.
pub const RETRY_FLOOR: Duration = Duration::from_secs(1);

pub fn sync_config() -> LifecycleSyncConfig {
    LifecycleSyncConfig {
        list_page_size: PAGE_SIZE,
        retry_delay: Duration::from_millis(100),
        idle_timeout: Duration::from_secs(30),
        ..LifecycleSyncConfig::default()
    }
}

/// Poll `condition` every 20 ms until it holds; panics after `timeout`.
pub async fn eventually(timeout: Duration, what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// [`SESSIONS`] real sessions, as a server lists them (newest first): made
/// on the REST server and listed back from it once.
pub async fn real_sessions() -> Vec<Session> {
    let controller = Arc::new(TestTaskController::new());
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(API_KEY.to_string()),
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        ..ah_rest_server::ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(controller, config).await;
    let client =
        RestClient::from_url(&harness.rest_url, AuthConfig::with_api_key(API_KEY)).expect("client");
    for n in 0..SESSIONS {
        let mut request = RestHarness::sample_task_request();
        request.prompt = format!("session {n}");
        client.create_task(&request).await.expect("the server creates the task");
    }
    let filters = FilterQuery {
        per_page: Some(100),
        ..FilterQuery::default()
    };
    let listed = client.list_sessions(Some(&filters)).await.expect("the session list");
    assert_eq!(listed.items.len(), SESSIONS, "the sessions made");
    listed.items
}

// ---------------------------------------------------------------------------
// The upstream stand-in
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Hub {
    pub sessions: Mutex<Vec<Session>>,
    /// Where in the list each page asked for starts, in order, with when it
    /// was asked for.
    pub pages: Mutex<Vec<(u32, Instant)>>,
    /// The `after` of every feed opened, in order.
    pub feeds: Mutex<Vec<Option<String>>>,
    /// List requests being answered right now, and the most at once.
    pub listing: AtomicUsize,
    pub most_listing: AtomicUsize,
    /// The next request for a page starting here is never answered.
    pub hang_start: Mutex<Option<u32>>,
    /// Whether hanging that page also stalls the health probe, as a server
    /// whose workers are all busy does.
    pub hang_stalls_probe: AtomicBool,
    /// The health probe is not answered while this is set.
    pub stalled: AtomicBool,
    /// How long each page takes.
    pub page_delay: Mutex<Duration>,
    /// Before answering a page starting at one of these places, delete the
    /// sessions at its positions (once), as a server does while a resync
    /// reads its list.
    pub delete_before_start: Mutex<Vec<(u32, Vec<usize>)>>,
    /// Page by `page` only and ignore `offset`, as a server from before
    /// #675 does.
    pub by_page: AtomicBool,
    /// Every accepted connection, so the test can cut them all.
    pub connections: Mutex<JoinSet<()>>,
}

impl Hub {
    /// Where each page asked for starts.
    pub fn starts(&self) -> Vec<u32> {
        self.pages.lock().unwrap().iter().map(|(page, _)| *page).collect()
    }

    pub fn page_requests(&self) -> Vec<(u32, Instant)> {
        self.pages.lock().unwrap().clone()
    }

    /// Delete the sessions at these positions of the list.
    pub fn delete(&self, positions: &[usize]) {
        let mut sessions = self.sessions.lock().unwrap();
        let mut position = 0;
        sessions.retain(|_| {
            let keep = !positions.contains(&position);
            position += 1;
            keep
        });
    }

    pub fn session_ids(&self) -> Vec<String> {
        self.sessions.lock().unwrap().iter().map(|session| session.id.clone()).collect()
    }

    pub fn feeds(&self) -> Vec<Option<String>> {
        self.feeds.lock().unwrap().clone()
    }

    /// Cut every connection, as a peer's HTTP/2 keep-alive timeout does when
    /// a stalled server stops answering its PINGs. New connections are still
    /// accepted.
    pub async fn cut(&self) {
        let mut connections = std::mem::take(&mut *self.connections.lock().unwrap());
        connections.shutdown().await;
    }
}

/// Counts a list request while it is answered.
pub struct Listing(Arc<Hub>);

impl Listing {
    fn start(hub: &Arc<Hub>) -> Self {
        let now = hub.listing.fetch_add(1, Ordering::SeqCst) + 1;
        hub.most_listing.fetch_max(now, Ordering::SeqCst);
        Self(hub.clone())
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.0.listing.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn query_number(query: &HashMap<String, String>, keys: &[&str]) -> Option<u32> {
    keys.iter().find_map(|key| query.get(*key)).and_then(|value| value.parse().ok())
}

async fn healthz(State(hub): State<Arc<Hub>>) -> impl IntoResponse {
    while hub.stalled.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    axum::Json(serde_json::json!({"status": "ok"}))
}

async fn lifecycle_feed(
    State(hub): State<Arc<Hub>>,
    Query(query): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let after = query.get("after").cloned();
    hub.feeds.lock().unwrap().push(after.clone());
    let first = match after {
        // A cursor of this feed: nothing changed since.
        Some(cursor) => Event::default().event(SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT).data(
            serde_json::to_string(&SessionLifecycleCaughtUp {
                cursor,
                replayed: 0,
            })
            .expect("caught_up frame"),
        ),
        None => Event::default().event(SESSION_LIFECYCLE_RESYNC_SSE_EVENT).data(
            serde_json::to_string(&SessionLifecycleResync {
                cursor: RESYNC_CURSOR.to_string(),
                reason: SessionLifecycleResyncReason::NoCursor,
            })
            .expect("resync frame"),
        ),
    };
    let frames = futures_util::StreamExt::chain(
        futures_util::stream::once(async move { Ok::<_, Infallible>(first) }),
        futures_util::stream::pending(),
    );
    Sse::new(frames).keep_alive(KeepAlive::default())
}

async fn list_sessions(
    State(hub): State<Arc<Hub>>,
    Query(query): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let page = query_number(&query, &["page"]).unwrap_or(1).max(1);
    let per_page = query_number(&query, &["perPage", "per_page", "limit"])
        .expect("the resync names its page size") as usize;
    let offset = query_number(&query, &["offset"]).filter(|_| !hub.by_page.load(Ordering::SeqCst));
    let asked_start = offset.unwrap_or((page - 1) * per_page as u32);
    hub.pages.lock().unwrap().push((asked_start, Instant::now()));
    let _listing = Listing::start(&hub);
    let hang = {
        let mut hang_start = hub.hang_start.lock().unwrap();
        if *hang_start == Some(asked_start) {
            *hang_start = None;
            true
        } else {
            false
        }
    };
    if hang {
        if hub.hang_stalls_probe.load(Ordering::SeqCst) {
            hub.stalled.store(true, Ordering::SeqCst);
        }
        futures_util::future::pending::<()>().await;
    }
    let delay = *hub.page_delay.lock().unwrap();
    tokio::time::sleep(delay).await;
    let deletion = {
        let mut delete_before_start = hub.delete_before_start.lock().unwrap();
        delete_before_start
            .iter()
            .position(|(at, _)| *at == asked_start)
            .map(|found| delete_before_start.remove(found).1)
    };
    if let Some(positions) = deletion {
        hub.delete(&positions);
    }
    let sessions = hub.sessions.lock().unwrap().clone();
    let start = (asked_start as usize).min(sessions.len());
    let items: Vec<Session> = sessions.iter().skip(start).take(per_page).cloned().collect();
    let next_page = (start + per_page < sessions.len()).then(|| (page + 1).to_string());
    axum::Json(SessionListResponse {
        items,
        next_page,
        total: Some(sessions.len() as u32),
        offset: offset.map(|_| start as u32),
    })
}

/// Serve `hub` on loopback.
pub fn start_hub(hub: Arc<Hub>) -> (String, tokio::task::JoinHandle<()>) {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let addr: SocketAddr = std_listener.local_addr().expect("address");
    let listener = tokio::net::TcpListener::from_std(std_listener).expect("listener");
    let app = Router::new()
        .route("/api/v1/healthz", get(healthz))
        .route("/api/v1/session-lifecycle/events", get(lifecycle_feed))
        .route("/api/v1/sessions", get(list_sessions))
        .with_state(hub.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let service = hyper_util::service::TowerToHyperService::new(app.clone());
            hub.connections.lock().unwrap().spawn(async move {
                let builder = hyper_util::server::conn::auto::Builder::new(
                    hyper_util::rt::TokioExecutor::new(),
                );
                let _ =
                    builder.serve_connection(hyper_util::rt::TokioIo::new(stream), service).await;
            });
        }
    });
    (format!("http://{addr}"), task)
}

/// Follow each `(name, url)` server with `config`.
pub fn follow(
    servers: &[(&str, &str)],
    config: LifecycleSyncConfig,
) -> (ServerConnectionPool, LifecycleSync) {
    let pool = ServerConnectionPool::new(pool_config(), Arc::new(CatalogOnlyResolver));
    let catalog: BTreeMap<String, ServerEntry> =
        servers.iter().map(|(name, url)| (name.to_string(), entry(url))).collect();
    pool.reconcile(&catalog);
    let sync = LifecycleSync::start(&pool, RemoteSessionIndex::new(), config);
    (pool, sync)
}

/// Whether `server` was resynced and its index holds every session `hub`
/// lists now. (The stand-in's feed replays nothing, so a session deleted
/// after it was read stays in the index.)
pub fn resynced(sync: &LifecycleSync, server: &str, hub: &Hub) -> bool {
    sync.index()
        .sync_status_of(server)
        .is_some_and(|status| status.full_resyncs >= 1)
        && hub.session_ids().iter().all(|id| sync.index().get_on(server, id).is_some())
}

/// The two requests for the page starting at `start`: the one that was
/// dropped and its retry.
pub fn retried(requests: &[(u32, Instant)], start: u32) -> (Instant, Instant) {
    let at: Vec<Instant> =
        requests.iter().filter(|(p, _)| *p == start).map(|(_, at)| *at).collect();
    assert_eq!(
        at.len(),
        2,
        "the page at {start} asked for twice: {requests:?}"
    );
    (at[0], at[1])
}
