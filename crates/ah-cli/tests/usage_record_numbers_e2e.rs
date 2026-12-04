// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A usage record lost before it reached the reader, at the remote proxy or
//! in a hub that restarted, reaches the reader as a gap
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Record numbers (`seq`)"; M2f
//! of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`,
//! `a_record_dropped_at_the_proxy_reaches_the_reader_as_a_gap`).
//!
//! End to end, with every component real:
//!
//! - **the proxy**: `llm_api_proxy`'s `UsageForwarder`, which numbers each
//!   record when it is emitted and holds what the hub has not taken in its
//!   bounded backlog, posting through its real `ServerClient`;
//! - **the hub**: `ah-rest-server` in process (`RestHarness`, real router,
//!   real database, real REST authentication), which forwards the records on
//!   the session's event stream;
//! - **the recorder's feed**: `ah-cli`'s `HubUsageSource`, the recorder's
//!   reader of that stream, feeding `ah_tui`'s `LiveUsageFeed`, which reads
//!   the numbers (`offer_remote`).
//!
//! Three cases:
//!
//! - a hub outage, seen by the proxy, during which five records overflow a
//!   backlog of three: the two oldest are dropped at the proxy, and the
//!   reader gets a gap marker, then records 3-5, with the hole 1-2 recorded;
//! - the control: no outage, records 1-5, no gap;
//! - a hub restart: the hub took records 1-2 and restarted before any reader
//!   took them; the reader of the restarted hub gets a gap marker, then
//!   record 3.
//!
//! # Mocks
//!
//! - **A loopback TCP relay** (`Relay`) carries the proxy's posts to the hub.
//!   It is the proxy's route to the hub, so it is where the outage is made
//!   (a relay with no upstream closes each connection unanswered, which the
//!   proxy's client sees as a failed post, as from a hub that is down) and
//!   where the restarted hub, on a new port, is reached at the proxy's old
//!   address. Justified: the hub cannot be made unreachable for one client
//!   on demand, nor restarted on the same port in process. Every connection
//!   it forwards is forwarded byte for byte. The reader reads the hub
//!   directly.
//! - **The hub's restart** is the harness's: the running server is stopped
//!   and another started over the same database, which keeps the tokens and
//!   the proxy bindings but not the records in the stopped hub's memory, as
//!   in a real restart with persistence off (LRC-AREQ7's default).
//!
//! Each test writes its transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::agent::remote_llm_proxy::usage_feed::HubUsageSource;
use ah_rest_api_contract::{LlmProxyUsageItem, SessionEvent, SessionLlmUsageEvent};
use ah_rest_client::{AuthConfig, AuthMethod, RestClient};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_tui::live_usage_feed::{LiveUsageFeed, NumberHole, RemoteUsageSource as _};
use futures::StreamExt as _;
use llm_api_proxy::remote::{
    BacklogBounds, RetryPolicy, ServerClient, ServiceToken, UsageFeedConfig, UsageForwarder,
    UsageSink as _,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::net::{TcpListener, TcpStream};

/// How long a test waits for a state before failing.
const SETTLE: Duration = Duration::from_secs(45);

/// The capture session every record of a test is produced under.
const CAPTURE_SESSION: &str = "cs-e2e";

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-usage-record-numbers-e2e");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The proxy's route to the hub (see the module documentation, "Mocks").
struct Relay {
    url: String,
    upstream: Arc<Mutex<Option<SocketAddr>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Relay {
    async fn start(upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
        let url = format!("http://{}", listener.local_addr().expect("relay address"));
        let upstream = Arc::new(Mutex::new(Some(upstream)));
        let current = Arc::clone(&upstream);
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let target = *current.lock().expect("relay upstream");
                match target {
                    Some(target) => {
                        tokio::spawn(forward(client, target));
                    }
                    // The hub is down for the proxy: the connection is closed
                    // with no answer.
                    None => drop(client),
                }
            }
        });
        Self {
            url,
            upstream,
            task,
        }
    }

    /// Route the proxy's later connections to `upstream`, or nowhere.
    fn route(&self, upstream: Option<SocketAddr>) {
        *self.upstream.lock().expect("relay upstream") = upstream;
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Copy `client` to `upstream` and back, byte for byte.
async fn forward(mut client: TcpStream, upstream: SocketAddr) {
    let Ok(mut server) = TcpStream::connect(upstream).await else {
        return;
    };
    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
}

/// The hub's configuration: single-user, with an owner key.
fn hub_config(owner_key: &str) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(owner_key.to_string()),
        api_keys: Some(HashMap::new()),
        jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

/// The socket address a harness serves on.
fn address_of(harness: &RestHarness) -> SocketAddr {
    harness
        .rest_url
        .strip_prefix("http://")
        .expect("the harness serves plain HTTP on loopback")
        .trim_end_matches('/')
        .parse()
        .expect("server socket address")
}

/// A token the owner mints at `path` under `/api/v1/llm-proxy`.
async fn created_token(harness: &RestHarness, owner_key: &str, path: &str, body: Value) -> String {
    let response = reqwest::Client::new()
        .post(format!("{}/api/v1/llm-proxy{path}", harness.rest_url))
        .header("authorization", format!("ApiKey {owner_key}"))
        .json(&body)
        .send()
        .await
        .expect("token request");
    assert_eq!(response.status().as_u16(), 201, "{path}");
    response.json::<Value>().await.expect("JSON")["token"]
        .as_str()
        .expect("token")
        .to_string()
}

/// One test's world: the hub, the proxy posting to it through the relay,
/// and the identity of the session the proxy records for.
struct World {
    hub: RestHarness,
    owner_key: String,
    relay: Relay,
    forwarder: Arc<UsageForwarder>,
    session: String,
    device: String,
    token_sha256: String,
}

impl World {
    /// The world of test `name`, the proxy's backlog holding at most
    /// `backlog_items` items.
    async fn start(name: &str, backlog_items: usize) -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let hub = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            hub_config(&owner_key),
        )
        .await;
        let service = created_token(
            &hub,
            &owner_key,
            "/service-tokens",
            json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
        )
        .await;
        let device = uuid::Uuid::new_v4().simple().to_string();
        let device_token = created_token(
            &hub,
            &owner_key,
            "/device-tokens",
            json!({"device_id": device, "label": "proxy device"}),
        )
        .await;
        let relay = Relay::start(address_of(&hub)).await;
        let client = ServerClient::without_connection_reuse(
            &relay.url,
            ServiceToken::new(&service).expect("service token"),
            None,
            Duration::from_secs(5),
        )
        .expect("server client");
        let mut config = UsageFeedConfig::new(16);
        config.retry = RetryPolicy {
            first_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(100),
        };
        config.bounds = BacklogBounds {
            max_items: backlog_items,
            max_bytes: 1024 * 1024,
        };
        let forwarder = UsageForwarder::start_configured(Arc::new(client), config);
        Self {
            hub,
            owner_key,
            relay,
            forwarder,
            session: format!("ses-{name}-{}", uuid::Uuid::new_v4().simple()),
            device,
            token_sha256: hex::encode(Sha256::digest(device_token.as_bytes())),
        }
    }

    /// The proxy's item for the session: a record of request `id`, or the
    /// capture session's opening notice. Numbered by the forwarder.
    fn item(&self, id: Option<&str>) -> LlmProxyUsageItem {
        LlmProxyUsageItem {
            capture_session_id: CAPTURE_SESSION.into(),
            ah_session_id: self.session.clone(),
            device_id: self.device.clone(),
            token_sha256: self.token_sha256.clone(),
            seq: None,
            record: id.map(|id| SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                role: b"main".to_vec(),
                source: b"remote-proxy".to_vec(),
                session_id: Some(self.session.as_bytes().to_vec()),
                ..Default::default()
            }),
        }
    }

    /// Wait until `hub`'s owner stream of the session carries every one of
    /// `ids` (the hub took them), or, with no ids, until the hub serves the
    /// stream at all (`404` until the proxy's first item for the session
    /// reached it). Read with plain HTTP, as an observer: the recorder's
    /// feed under test is not involved.
    async fn hub_has(&self, hub: &RestHarness, ids: &[&str]) {
        let deadline = tokio::time::Instant::now() + SETTLE;
        let http = reqwest::Client::new();
        let response = loop {
            let response = http
                .get(format!(
                    "{}/api/v1/sessions/{}/events",
                    hub.rest_url, self.session
                ))
                .header("authorization", format!("ApiKey {}", self.owner_key))
                .send()
                .await
                .expect("events request");
            if response.status().as_u16() != 404 {
                break response;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the hub never served the session"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(response.status().as_u16(), 200, "the owner's stream");
        let mut stream = Box::pin(response.bytes_stream());
        let mut text = String::new();
        while !ids.iter().all(|id| text.contains(id)) {
            match tokio::time::timeout_at(deadline, stream.next()).await {
                Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(&chunk)),
                other => panic!("the hub's stream ended without {ids:?}: {other:?}; got {text}"),
            }
        }
    }

    /// The recorder's feed of the session, reading `hub`.
    fn reader(
        &self,
        hub: &RestHarness,
    ) -> futures::stream::BoxStream<'static, SessionLlmUsageEvent> {
        let client = RestClient::from_url(
            &hub.rest_url,
            AuthConfig {
                method: AuthMethod::ApiKey(self.owner_key.clone()),
                ..AuthConfig::default()
            },
        )
        .expect("hub client");
        HubUsageSource::new(client).records(self.session.clone())
    }
}

/// What the recorder's feed passes on from `records` until it has passed
/// the record of `last`: request ids, and `<gap>` for a gap marker.
async fn read_until(
    log: &mut TestLog,
    records: &mut futures::stream::BoxStream<'static, SessionLlmUsageEvent>,
    feed: &mut LiveUsageFeed,
    last: &str,
) -> Vec<String> {
    let mut passed = Vec::new();
    let deadline = tokio::time::Instant::now() + SETTLE;
    while !passed.iter().any(|id| id == last) {
        let record = match tokio::time::timeout_at(deadline, records.next()).await {
            Ok(Some(record)) => record,
            other => panic!("the reader stopped before {last}: {other:?}; passed {passed:?}"),
        };
        log.line(format!(
            "read {} seq {:?}",
            record.request_id_str(),
            record.number.as_ref().map(|number| number.seq)
        ));
        for event in feed.offer_remote(record) {
            if let SessionEvent::LlmUsage(record) = event {
                passed.push(if record.source == b"gap" {
                    "<gap>".to_string()
                } else {
                    record.request_id_str().into_owned()
                });
            }
        }
    }
    log.line(format!(
        "passed on: {passed:?}; holes: {:?}",
        feed.number_holes()
    ));
    passed
}

fn ids(name: &str, range: std::ops::RangeInclusive<u32>) -> Vec<String> {
    range.map(|n| format!("{name}-r{n}")).collect()
}

/// The proxy runs through a hub outage with a backlog of three, and five
/// records arrive meanwhile: it drops records 1-2 (counted `backlog_full`),
/// and once the hub is back the reader gets a gap marker, then records 3-5,
/// and records the hole 1-2; the figures are partial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_dropped_at_the_proxy_reaches_the_reader_as_a_gap() {
    let name = "dropped";
    let mut log = TestLog::new(name);
    // A backlog of three: five records held through the outage drop the
    // two oldest.
    let world = World::start(name, 3).await;
    // The capture session's opening notice binds the session at the hub, so
    // the reader is served from its first connection.
    world.forwarder.emit(world.item(None));
    world.hub_has(&world.hub, &[]).await;
    let mut records = world.reader(&world.hub);

    world.relay.route(None);
    let ids = ids(name, 1..=5);
    for id in &ids {
        world.forwarder.emit(world.item(Some(id)));
    }
    let deadline = tokio::time::Instant::now() + SETTLE;
    while world.forwarder.drops().backlog_full < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the backlog dropped nothing"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    world.relay.route(Some(address_of(&world.hub)));
    log.line(format!("proxy drops: {:?}", world.forwarder.drops()));

    let mut feed = LiveUsageFeed::new();
    let passed = read_until(&mut log, &mut records, &mut feed, &ids[4]).await;
    // Vacuity guard: the loss happened at the proxy, and was counted there.
    assert_eq!(
        world.forwarder.drops().by_reason(),
        [
            ("queue_full", 0),
            ("backlog_full", 2),
            ("refused", 0),
            ("backlog_file", 0)
        ],
        "the proxy dropped the two oldest records for room, and nothing else"
    );
    assert_eq!(
        passed,
        ["<gap>", ids[2].as_str(), ids[3].as_str(), ids[4].as_str()],
        "a gap marker, then the records the proxy kept"
    );
    assert_eq!(
        feed.number_holes(),
        &[NumberHole {
            capture_session_id: CAPTURE_SESSION.into(),
            first: 1,
            last: 2,
        }]
    );
    assert!(feed.ledger().figures_partial(), "the figures are partial");
    world.hub.shutdown();
}

/// The control: with no outage the reader gets records 1-5, no gap marker
/// and no hole, and the figures are complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_no_drop_the_reader_gets_every_record_and_no_gap() {
    let name = "control";
    let mut log = TestLog::new(name);
    // The default backlog: room for every record.
    let world = World::start(name, BacklogBounds::default().max_items).await;
    world.forwarder.emit(world.item(None));
    world.hub_has(&world.hub, &[]).await;
    let mut records = world.reader(&world.hub);
    let ids = ids(name, 1..=5);
    for id in &ids {
        world.forwarder.emit(world.item(Some(id)));
    }

    let mut feed = LiveUsageFeed::new();
    let passed = read_until(&mut log, &mut records, &mut feed, &ids[4]).await;
    assert_eq!(passed, ids, "every record, in order, and no gap marker");
    assert!(feed.number_holes().is_empty());
    assert!(!feed.ledger().figures_partial(), "the figures are complete");
    assert_eq!(
        world.forwarder.drops().by_reason().iter().map(|(_, n)| n).sum::<u64>(),
        0
    );
    world.hub.shutdown();
}

/// The hub took records 1-2 and restarted before a reader took them: the
/// restarted hub (persistence off) holds none of them, and its reader gets a
/// gap marker, then record 3, with the hole 1-2 recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_a_hub_lost_in_a_restart_reach_the_reader_as_a_gap() {
    let name = "restart";
    let mut log = TestLog::new(name);
    let world = World::start(name, BacklogBounds::default().max_items).await;
    let ids = ids(name, 1..=3);
    world.forwarder.emit(world.item(None));
    for id in &ids[..2] {
        world.forwarder.emit(world.item(Some(id)));
    }
    // Vacuity guard: the first hub took records 1-2 (an observer reads them
    // on its stream), and the proxy dropped nothing.
    world.hub_has(&world.hub, &[&ids[0], &ids[1]]).await;
    // ... and its answers reached the proxy, which holds nothing more (a
    // post still in flight would be posted again to the restarted hub).
    let deadline = tokio::time::Instant::now() + SETTLE;
    while world.forwarder.held() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the proxy still holds items"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        world.forwarder.drops().by_reason().iter().map(|(_, n)| n).sum::<u64>(),
        0
    );

    let World {
        hub,
        owner_key,
        relay,
        forwarder,
        session,
        device,
        token_sha256,
    } = world;
    let database = Arc::clone(&hub.db);
    hub.shutdown();
    let restarted = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        hub_config(&owner_key),
        database,
    )
    .await;
    relay.route(Some(address_of(&restarted)));
    let world = World {
        hub: restarted,
        owner_key,
        relay,
        forwarder,
        session,
        device,
        token_sha256,
    };
    log.line(format!("restarted hub at {}", world.hub.rest_url));
    world.forwarder.emit(world.item(Some(&ids[2])));
    world.hub_has(&world.hub, &[&ids[2]]).await;

    let mut records = world.reader(&world.hub);
    let mut feed = LiveUsageFeed::new();
    let passed = read_until(&mut log, &mut records, &mut feed, &ids[2]).await;
    assert_eq!(
        passed,
        ["<gap>", ids[2].as_str()],
        "a gap marker, then the record the restarted hub took"
    );
    assert_eq!(
        feed.number_holes(),
        &[NumberHole {
            capture_session_id: CAPTURE_SESSION.into(),
            first: 1,
            last: 2,
        }]
    );
    assert!(feed.ledger().figures_partial());
    world.hub.shutdown();
}
