// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Federated-Remote-Daemon M3: the daemon's session routing table
//! (`ah_server::session_router`, `specs/Remote-Mode.md` §3.5).
//!
//! Every test runs the real `ah-rest-server` (its session store, its stop,
//! prompt, diff, timeline and session handlers, its lifecycle feed) behind a
//! recording proxy (`common/recording_proxy.rs`) that numbers the TCP
//! connections it accepts and records which one carried each request, so the
//! tests read on the server side of the wire which operations arrived and
//! over which connection. The routed operations go through the real
//! control-socket loop (`serve_daemon_control_socket`) where the wire is
//! under test.
//!
//! Each test writes its tracing output to its own log file and prints the
//! path and size only on failure.

#[path = "common/recording_proxy.rs"]
mod recording_proxy;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_ipc::BoxedIpcStream;
use ah_rest_api_contract::{SessionFileDiffQuery, SessionPromptRequest};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_server::adaptive_stream::AdaptiveStreamConfig;
use ah_server::lifecycle_sync::LifecycleSyncConfig;
use ah_server::rpc::client::route_session_on_stream;
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::server_pool::{
    BackoffPolicy, CatalogOnlyResolver, ConnectionState, ServerConnectionPool, ServerPoolConfig,
};
use ah_server::session_index::RemoteSessionIndex;
use ah_server::session_router::{
    Locality, SessionOperation, SessionRequest, SessionRouteReply, SessionRouterConfig,
    SessionRoutingTable, StoreSessionLookup,
};
use ah_server::test_support::NullTaskManager;
use ah_server::upstream::UpstreamBroker;
use recording_proxy::{DIFF_MARKER, RecordingController, RecordingProxy, launch_session_with_diff};
use tokio::time::Instant;

const API_KEY: &str = "frd-m3-fixture-key-7c1d";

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
            "ah-server-frd-m3-{name}-{}-{}.log",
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
// Fixture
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

/// `backoff`: the first retry's delay; a long one keeps an offline server
/// from being retried during a test.
fn pool_config(backoff: Duration) -> ServerPoolConfig {
    ServerPoolConfig {
        backoff: BackoffPolicy {
            initial: backoff,
            max: backoff * 4,
            jitter: 0.2,
        },
        probe_interval: Duration::from_millis(300),
        probe_timeout: Duration::from_secs(2),
        stream_idle_timeout: Duration::from_secs(5),
        stability_window: Duration::from_millis(300),
        catalog_poll_interval: Duration::from_millis(100),
        ..ServerPoolConfig::default()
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

/// The real server, the proxy in front of it, and a pool connected to the
/// proxy as server "hub" (plus whatever else `extra` names).
struct Upstream {
    controller: RecordingController,
    harness: RestHarness,
    proxy: RecordingProxy,
    pool: ServerConnectionPool,
    _workspace: tempfile::TempDir,
}

impl Upstream {
    async fn start(backoff: Duration, extra: &[(&str, &str)]) -> Self {
        let controller = RecordingController::new();
        let harness =
            RestHarness::start_with_config(Arc::new(controller.clone()), harness_config()).await;
        let proxy = RecordingProxy::start(&harness.rest_url);
        let pool = ServerConnectionPool::new(pool_config(backoff), Arc::new(CatalogOnlyResolver));
        let mut catalog = BTreeMap::from([("hub".to_string(), entry(&proxy.url()))]);
        for (name, url) in extra {
            catalog.insert(name.to_string(), entry(url));
        }
        pool.reconcile(&catalog);
        Self {
            controller,
            harness,
            proxy,
            pool,
            _workspace: tempfile::tempdir().expect("workspace dir"),
        }
    }

    fn broker(&self) -> UpstreamBroker {
        UpstreamBroker::with_config(
            self.pool.clone(),
            LifecycleSyncConfig {
                retry_delay: Duration::from_millis(100),
                idle_timeout: Duration::from_secs(30),
                ..LifecycleSyncConfig::default()
            },
            AdaptiveStreamConfig::default(),
        )
    }

    async fn session_with_diff(&self) -> String {
        launch_session_with_diff(
            &self.harness.rest_url,
            API_KEY,
            &self._workspace.path().join("ws"),
        )
        .await
    }

    async fn wait_online(&self, server: &str) {
        eventually(Duration::from_secs(15), "the server online", || {
            self.pool
                .status_of(server)
                .is_some_and(|row| row.state == ConnectionState::Online)
        })
        .await;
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

/// A control-socket client served by the real connection loop.
fn connect(broker: Option<UpstreamBroker>) -> BoxedIpcStream {
    let (client, server) = tokio::io::duplex(1 << 20);
    tokio::spawn(async move {
        let _ = serve_daemon_control_socket(
            Arc::new(NullTaskManager),
            server,
            None,
            None,
            None,
            ControlPeer::anonymous(),
            broker,
        )
        .await;
    });
    Box::new(client)
}

async fn route(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    operation: SessionOperation,
) -> SessionRouteReply {
    let request = SessionRequest {
        session_id: session_id.to_string(),
        server: None,
        operation,
    };
    route_session_on_stream(stream, &request)
        .await
        .unwrap_or_else(|error| panic!("the daemon routes {request:?}: {error}"))
}

fn remote_body(reply: SessionRouteReply) -> serde_json::Value {
    match reply {
        SessionRouteReply::Remote { server, body } => {
            assert_eq!(server, "hub");
            body
        }
        other => panic!("expected the hub's answer, got {other:?}"),
    }
}

/// A well-formed session id no server holds.
fn unknown_session_id() -> String {
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default() as u64;
    format!("00000000-0000-4000-8000-{:012x}", nanos & 0xffff_ffff_ffff)
}

fn session_path(session_id: &str, rest: &str) -> String {
    format!("/api/v1/sessions/{session_id}{rest}")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A session on a connected server, listed by the lifecycle feed, is read,
/// prompted, diffed (whole and per file), given its timeline and stopped
/// through the control socket. Each operation arrives at the real server on
/// the connection that carries the daemon's lifecycle feed — the pool's one
/// connection, which is the only one the proxy ever accepts — and has its
/// server-side effect: the prompt reaches the session, the stop reaches the
/// server's task controller.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_socket_routes_every_session_operation_over_the_pooled_connection() {
    let log = TestLog::new("routes-every-operation");
    let upstream = Upstream::start(Duration::from_millis(100), &[]).await;
    let session = upstream.session_with_diff().await;
    let broker = upstream.broker();
    eventually(
        Duration::from_secs(15),
        "the index lists the session",
        || broker.index().server_of(&session).as_deref() == Some("hub"),
    )
    .await;
    let mut stream = connect(Some(broker.clone()));

    let body = remote_body(route(&mut stream, &session, SessionOperation::Get).await);
    assert_eq!(body["id"], session.as_str(), "{body}");

    let prompt = SessionPromptRequest {
        prompt: "routed follow-up".to_string(),
        from: None,
        operation_id: None,
    };
    let body = remote_body(route(&mut stream, &session, SessionOperation::Prompt(prompt)).await);
    log.note(format!("prompt answer: {body}"));
    assert_eq!(body["accepted"], true, "{body}");
    let delivered = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let delivered = upstream.controller.delivered(&session).await;
            if delivered.iter().any(|text| text.contains("routed follow-up")) {
                return delivered;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the prompt reaches the session on the server");
    log.note(format!("delivered: {delivered:?}"));

    let body = remote_body(
        route(
            &mut stream,
            &session,
            SessionOperation::Diff {
                path: None,
                query: SessionFileDiffQuery::default(),
            },
        )
        .await,
    );
    assert!(
        body["diff"]
            .as_str()
            .is_some_and(|diff| diff.contains(&format!("+{DIFF_MARKER}"))),
        "{body}"
    );
    let body = remote_body(
        route(
            &mut stream,
            &session,
            SessionOperation::Diff {
                path: Some("app.txt".to_string()),
                query: SessionFileDiffQuery::default(),
            },
        )
        .await,
    );
    assert!(
        body["diff"].as_str().is_some_and(|diff| diff.contains(DIFF_MARKER)),
        "{body}"
    );

    let body = remote_body(route(&mut stream, &session, SessionOperation::Timeline).await);
    assert!(body.is_object(), "{body}");

    assert!(upstream.controller.stops().is_empty());
    let body = remote_body(
        route(
            &mut stream,
            &session,
            SessionOperation::Stop {
                reason: Some("routed".to_string()),
            },
        )
        .await,
    );
    log.note(format!("stop answer: {body}"));
    assert_eq!(upstream.controller.stops(), vec![session.clone()]);

    // Server side: every operation arrived on the feed's connection, and the
    // pool's connection is the only one there is.
    let feed = upstream
        .proxy
        .connection_of(ah_rest_api_contract::SESSION_LIFECYCLE_EVENTS_PATH)
        .expect("the lifecycle feed rides the pool");
    for (method, path) in [
        ("GET", session_path(&session, "")),
        ("POST", session_path(&session, "/prompt")),
        ("GET", session_path(&session, "/diff")),
        ("GET", session_path(&session, "/diff/app.txt")),
        ("GET", session_path(&session, "/timeline")),
        ("POST", session_path(&session, "/stop")),
    ] {
        let seen = upstream.proxy.requests_to(method, &path);
        assert_eq!(seen.len(), 1, "{method} {path}: {seen:?}");
        assert_eq!(seen[0].connection, feed, "{method} {path} rode the pool");
    }
    assert_eq!(
        upstream.proxy.accepted(),
        1,
        "one connection: {:?}",
        upstream.proxy.requests()
    );
    assert!(
        !log.contents().contains(API_KEY),
        "the key never reaches the log"
    );
}

/// A session nobody knows is asked for on every online server — once, on the
/// pooled connection — and not on an offline one, then answered `not_found`
/// naming the servers asked and the ones that could not be.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_session_is_looked_up_on_every_online_server_then_not_found() {
    let _log = TestLog::new("unknown-session");
    // "lab" is a port nothing listens on: it never comes online.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let lab = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let upstream = Upstream::start(Duration::from_millis(100), &[("lab", &lab)]).await;
    upstream.wait_online("hub").await;
    let broker = upstream.broker();
    let mut stream = connect(Some(broker.clone()));
    let unknown = unknown_session_id();

    let reply = route(
        &mut stream,
        &unknown,
        SessionOperation::Stop { reason: None },
    )
    .await;
    let SessionRouteReply::NotFound {
        session_id,
        searched,
        unreachable,
    } = reply
    else {
        panic!("an unknown session is not found: {reply:?}");
    };
    assert_eq!(session_id, unknown);
    assert_eq!(searched, vec!["hub".to_string()]);
    assert_eq!(unreachable.len(), 1, "{unreachable:?}");
    assert!(unreachable[0].starts_with("lab: "), "{unreachable:?}");

    let lookups = upstream.proxy.requests_to("GET", &session_path(&unknown, ""));
    assert_eq!(lookups.len(), 1, "one lookup on the hub: {lookups:?}");
    assert!(
        upstream.proxy.requests_to("POST", &session_path(&unknown, "/stop")).is_empty(),
        "nothing is proxied for a session nobody knows"
    );
    assert!(upstream.controller.stops().is_empty());
    assert_eq!(upstream.proxy.accepted(), 1);
    assert_eq!(broker.router().locality(&unknown).await, None);

    // A malformed id is refused outright, before any lookup.
    let request = SessionRequest {
        session_id: "../escape".to_string(),
        server: None,
        operation: SessionOperation::Get,
    };
    let refused = route_session_on_stream(&mut stream, &request).await;
    assert!(refused.is_err(), "{refused:?}");
}

/// A session the index does not list yet (the table here has an index no
/// feed fills) is found by the lookup on the online server, proxied there on
/// the pooled connection, and added to the index, so the next operation goes
/// straight to it without a second lookup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_index_miss_is_found_on_an_online_server_and_added_to_the_index() {
    let _log = TestLog::new("index-miss");
    let upstream = Upstream::start(Duration::from_millis(100), &[]).await;
    let session = upstream.session_with_diff().await;
    upstream.wait_online("hub").await;
    let index = RemoteSessionIndex::new();
    let table = SessionRoutingTable::new(
        upstream.pool.downgrade(),
        index.clone(),
        None,
        SessionRouterConfig::default(),
    );
    assert_eq!(index.server_of(&session), None);

    let timeline = SessionRequest {
        session_id: session.clone(),
        server: None,
        operation: SessionOperation::Timeline,
    };
    let reply = table.route(&timeline).await.expect("routed");
    assert!(
        matches!(reply, SessionRouteReply::Remote { ref server, .. } if server == "hub"),
        "{reply:?}"
    );
    assert_eq!(index.server_of(&session).as_deref(), Some("hub"));
    let reply = table.route(&timeline).await.expect("routed");
    assert!(
        matches!(reply, SessionRouteReply::Remote { .. }),
        "{reply:?}"
    );
    assert_eq!(
        table.locality(&session).await,
        Some(Locality::Remote("hub".to_string()))
    );

    let lookups = upstream.proxy.requests_to("GET", &session_path(&session, ""));
    assert_eq!(lookups.len(), 1, "one lookup, then the index: {lookups:?}");
    let timelines = upstream.proxy.requests_to("GET", &session_path(&session, "/timeline"));
    assert_eq!(timelines.len(), 2);
    assert!(timelines.iter().all(|request| request.connection == lookups[0].connection));
    assert_eq!(upstream.proxy.accepted(), 1);
}

/// A session whose server is offline answers with that server's
/// `GetServerConnections` row, and the call never dials it: with the proxy
/// listening again (and the pool's retry far away), the call adds no
/// connection and no request, and the server's controller is asked nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offline_server_answers_with_its_status_without_a_connection_attempt() {
    let _log = TestLog::new("offline-server");
    let upstream = Upstream::start(Duration::from_secs(30), &[]).await;
    let session = upstream.session_with_diff().await;
    let broker = upstream.broker();
    eventually(
        Duration::from_secs(15),
        "the index lists the session",
        || broker.index().server_of(&session).is_some(),
    )
    .await;
    upstream.proxy.cut().await;
    eventually(Duration::from_secs(15), "the hub offline", || {
        upstream
            .pool
            .status_of("hub")
            .is_some_and(|row| row.state == ConnectionState::Offline)
    })
    .await;
    upstream.proxy.restore();
    let accepted = upstream.proxy.accepted();
    let requests = upstream.proxy.requests().len();

    let mut stream = connect(Some(broker.clone()));
    let reply = route(
        &mut stream,
        &session,
        SessionOperation::Stop { reason: None },
    )
    .await;
    let SessionRouteReply::ServerOffline { server, connection } = reply else {
        panic!("an offline server answers with its status: {reply:?}");
    };
    assert_eq!(server, "hub");
    let row = connection.expect("the hub's status row");
    assert_eq!(row.name, "hub");
    assert_eq!(row.state, ConnectionState::Offline);
    assert!(row.consecutive_failures >= 1, "{row:?}");
    assert!(row.next_retry_ms.is_some(), "{row:?}");
    assert_eq!(
        broker.router().locality(&session).await,
        Some(Locality::Remote("hub".to_string()))
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        upstream.proxy.accepted(),
        accepted,
        "no connection was dialled"
    );
    assert_eq!(upstream.proxy.requests().len(), requests);
    assert!(upstream.controller.stops().is_empty());
}

/// A session this daemon's own store holds is answered `local` and never
/// proxied, even when a connected server is asked about other sessions in
/// the same breath; a daemon with no upstream broker refuses to route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_session_is_answered_local_and_never_proxied() {
    let _log = TestLog::new("local-session");
    let upstream = Upstream::start(Duration::from_millis(100), &[]).await;
    let remote = upstream.session_with_diff().await;
    // This daemon's own store: a second real server's session store.
    let local_server =
        RestHarness::start_with_config(Arc::new(RecordingController::new()), harness_config())
            .await;
    let local = local_server.create_session().await;
    let broker = upstream.broker().with_local_sessions(Arc::new(StoreSessionLookup(
        local_server.session_store.clone(),
    )));
    eventually(
        Duration::from_secs(15),
        "the index lists the remote session",
        || broker.index().server_of(&remote).is_some(),
    )
    .await;
    let mut stream = connect(Some(broker.clone()));

    let reply = route(&mut stream, &local, SessionOperation::Stop { reason: None }).await;
    assert_eq!(reply, SessionRouteReply::Local);
    assert_eq!(
        broker.router().locality(&local).await,
        Some(Locality::Local)
    );
    let reply = route(&mut stream, &remote, SessionOperation::Get).await;
    assert!(
        matches!(reply, SessionRouteReply::Remote { .. }),
        "{reply:?}"
    );
    assert!(
        upstream.proxy.requests().iter().all(|request| !request.path.contains(&local)),
        "the local session never reached the server: {:?}",
        upstream.proxy.requests()
    );
    assert!(upstream.controller.stops().is_empty());

    let mut without_pool = connect(None);
    let request = SessionRequest {
        session_id: remote.clone(),
        server: None,
        operation: SessionOperation::Get,
    };
    let refused = route_session_on_stream(&mut without_pool, &request).await;
    assert_eq!(
        refused,
        Err(ah_server::rpc::server::SERVER_POOL_UNCONFIGURED.to_string())
    );
}
