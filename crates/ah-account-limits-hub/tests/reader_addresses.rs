// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reader reads a hub named by several addresses (milestone AL49 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "As implemented (AL49)";
//! `specs/Self-Hosted-Fleet.md` §3.10).
//!
//! A real `ah-rest-server` hub (`RestHarness`, a real database, API-key
//! authentication) is reached through the reader's production transport
//! (`RestHubTransport` over `ah_rest_client`, walking the entry's addresses
//! with the `ah-config-types` resolver), and the reader falls back to the
//! device daemon's own local copy (`DaemonLocalCopy`) over a real SQLite
//! database.
//!
//! # Mocks
//!
//! The entry's addresses are loopback relays, `127.0.0.2:<port>` and
//! `127.0.0.3:<port>` (one port: the entry's validation requires it), each
//! in front of the real hub. A relay forwards the bytes of a connection to
//! the hub, or, as the test sets it, is not listening (the connection is
//! refused), accepts and never answers (a hung address), answers one fixed
//! status (a proxy answering `401` or `421` for that host name), or drops
//! every open connection (the address died under an open stream). A real
//! hub cannot be made to do these per address and on demand (external
//! determinism), and only the relay can count the connections that reach an
//! address, which is how the tests see the order the resolver chose. Every
//! address is loopback; every account, device and key is an invented
//! fixture.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_account_limits_hub::{
    HubAddresses, HubChoice, HubResolution, HubTarget, HubViewReader, ReadMode, ReaderSettings,
    RestHubTransport, StreamFrame, Viewed,
};
use ah_config_types::server::DEFAULT_REPROBE_INTERVAL;
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_api_contract::{
    AccountLimitHistoryQuery, AccountLimitsList, AccountLimitsQuery, AccountLimitsSyncStatus,
    view_origin, view_reason,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::ServerConfig;
use ah_rest_server::account_limits::manual::ManualRefresh;
use ah_rest_server::account_limits::relay::DaemonLocalCopy;
use ah_rest_server::account_limits::sync::SyncStatusHandle;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use futures::StreamExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const HUB_KEY: &str = "al49-invented-hub-key-3f9a";
const HUB_ACCOUNT: &str = "claude:al49-hub-only";
const LOCAL_ACCOUNT: &str = "claude:al49-local-only";
const LOCAL_DEVICE: &str = "a49d0000000000000000000000000001";
const HUB_DEVICE: &str = "a49e0000000000000000000000000002";
const PRIMARY_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const FALLBACK_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn reading(device: &str, account: &str, used_percent: f64, seed: &str) -> WindowObservation {
    let observed = now_ms() - 60_000;
    WindowObservation {
        values: WindowValues {
            account_id: account.to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(observed + 3_600_000),
            window_seconds: None,
            observed_at_ms: observed,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".to_string()),
            device_id: device.to_string(),
            observation_id: ObservationId::derived(observed, seed.as_bytes()),
        },
        observed_at_raw_ms: observed,
        reset_basis: ResetBasis::Absolute,
    }
}

async fn record(db: &Database, observation: &WindowObservation) {
    AccountLimitStore::new(db.pool())
        .record_observation(DEFAULT_TENANT_ID, observation, None, now_ms())
        .await
        .expect("record an observation");
}

async fn start_hub() -> RestHarness {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        named_api_keys: Some(
            ah_rest_server::auth::NamedApiKeys::new([(
                "workstation-b".to_string(),
                HUB_KEY.to_string(),
            )])
            .expect("named keys"),
        ),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let hub = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    record(&hub.db, &reading(HUB_DEVICE, HUB_ACCOUNT, 34.0, "hub")).await;
    hub
}

/// The hub's socket address, from its URL.
fn hub_socket(hub: &RestHarness) -> SocketAddr {
    hub.rest_url
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .parse()
        .expect("the hub's socket address")
}

// ---------------------------------------------------------------------------
// The device
// ---------------------------------------------------------------------------

struct Device {
    local: Arc<DaemonLocalCopy>,
    _dir: tempfile::TempDir,
}

async fn device() -> Device {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open the device database"),
    );
    record(&db, &reading(LOCAL_DEVICE, LOCAL_ACCOUNT, 12.0, "local")).await;
    let sync = SyncStatusHandle::default();
    sync.publish(
        AccountLimitsSyncStatus {
            state: "connected".to_string(),
            server: Some("hub-a".to_string()),
            last_sync_at_ms: Some(now_ms() - 60_000),
            unreachable_since_ms: None,
            reason: None,
        },
        now_ms(),
    );
    Device {
        local: Arc::new(DaemonLocalCopy::new(
            db,
            None,
            Some(LOCAL_DEVICE.to_string()),
            ManualRefresh::default(),
            sync,
        )),
        _dir: dir,
    }
}

// ---------------------------------------------------------------------------
// The addresses: loopback relays in front of the hub (module docs)
// ---------------------------------------------------------------------------

/// What an address does with a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Nothing listens: the connection is refused.
    Down,
    /// The bytes go to the hub and back.
    Forward,
    /// Accepted, never answered.
    Hang,
    /// One fixed status, then the connection closes.
    Status(u16),
    /// The bytes go to the hub and back, but the hub's answer is held back
    /// this long after the connection was accepted (a hub slow to produce
    /// its response headers: a large list, a slow link).
    Slow(Duration),
}

struct Relay {
    at: SocketAddr,
    hub: SocketAddr,
    mode: Arc<Mutex<Mode>>,
    accepted: Arc<AtomicUsize>,
    listener: Option<tokio::task::JoinHandle<()>>,
    connections: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Relay {
    fn new(at: SocketAddr, hub: SocketAddr) -> Self {
        Self {
            at,
            hub,
            mode: Arc::new(Mutex::new(Mode::Down)),
            accepted: Arc::new(AtomicUsize::new(0)),
            listener: None,
            connections: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.at)
    }

    /// How many connections reached this address since the last reset.
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    fn reset_count(&self) {
        self.accepted.store(0, Ordering::SeqCst);
    }

    /// Drop every open connection (the address died under it).
    fn kill_connections(&self) {
        for connection in self.connections.lock().unwrap().drain(..) {
            connection.abort();
        }
    }

    async fn set(&mut self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
        if mode == Mode::Down {
            if let Some(listener) = self.listener.take() {
                listener.abort();
                let _ = listener.await;
            }
            self.kill_connections();
            return;
        }
        if self.listener.is_some() {
            return;
        }
        let listener = tokio::net::TcpListener::bind(self.at).await.expect("bind the relay");
        let (mode, accepted, connections, hub) = (
            Arc::clone(&self.mode),
            Arc::clone(&self.accepted),
            Arc::clone(&self.connections),
            self.hub,
        );
        self.listener = Some(tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                accepted.fetch_add(1, Ordering::SeqCst);
                let mode = *mode.lock().unwrap();
                let handle = tokio::spawn(serve(socket, mode, hub));
                connections.lock().unwrap().push(handle);
            }
        }));
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.abort();
        }
        self.kill_connections();
    }
}

async fn serve(mut socket: tokio::net::TcpStream, mode: Mode, hub: SocketAddr) {
    match mode {
        Mode::Down => {}
        Mode::Forward => {
            if let Ok(mut upstream) = tokio::net::TcpStream::connect(hub).await {
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
            }
        }
        Mode::Slow(delay) => {
            if let Ok(upstream) = tokio::net::TcpStream::connect(hub).await {
                let (mut from_client, mut to_client) = socket.into_split();
                let (mut from_hub, mut to_hub) = upstream.into_split();
                let request = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut from_client, &mut to_hub).await;
                });
                tokio::time::sleep(delay).await;
                let _ = tokio::io::copy(&mut from_hub, &mut to_client).await;
                request.abort();
            }
        }
        Mode::Hang => std::future::pending::<()>().await,
        Mode::Status(status) => {
            // Read the request head, then answer.
            let mut head = Vec::new();
            let mut chunk = [0u8; 1024];
            while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => head.extend_from_slice(&chunk[..read]),
                }
            }
            let body = r#"{"title":"from the relay","detail":"not a reason"}"#;
            let answer = format!(
                "HTTP/1.1 {status} Relay\r\ncontent-type: application/problem+json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    }
}

/// Two relays on one free port, `127.0.0.2` (the entry's `url`) and
/// `127.0.0.3` (its fallback), both down.
async fn relays(hub: &RestHarness) -> (Relay, Relay) {
    let hub = hub_socket(hub);
    for _ in 0..50 {
        let probe = std::net::TcpListener::bind((PRIMARY_IP, 0)).expect("bind a probe");
        let port = probe.local_addr().expect("its address").port();
        drop(probe);
        let free = |ip: Ipv4Addr| std::net::TcpListener::bind((ip, port)).is_ok();
        if free(PRIMARY_IP) && free(FALLBACK_IP) {
            return (
                Relay::new(SocketAddr::new(IpAddr::V4(PRIMARY_IP), port), hub),
                Relay::new(SocketAddr::new(IpAddr::V4(FALLBACK_IP), port), hub),
            );
        }
    }
    panic!("no port free on both loopback addresses");
}

// ---------------------------------------------------------------------------
// The reader
// ---------------------------------------------------------------------------

/// A test clock for the resolver's stickiness and re-probe: the real clock,
/// moved forward by what the test adds.
#[derive(Clone, Default)]
struct SkewedClock {
    ahead_ms: Arc<AtomicU64>,
}

impl SkewedClock {
    fn advance(&self, by: Duration) {
        self.ahead_ms.fetch_add(by.as_millis() as u64, Ordering::SeqCst);
    }
    fn clock(&self) -> ah_account_limits_hub::SelectorClock {
        let ahead = Arc::clone(&self.ahead_ms);
        Arc::new(move || Instant::now() + Duration::from_millis(ahead.load(Ordering::SeqCst)))
    }
}

fn reader(
    addresses: &[String],
    hub_timeout: Duration,
    device: &Device,
    clock: &SkewedClock,
) -> HubViewReader {
    let client = RestClient::from_url(&addresses[0], AuthConfig::with_api_key(HUB_KEY))
        .expect("client")
        .with_alternate_bases(&addresses[1..])
        .expect("the fallbacks share the url's scheme, port and path");
    let addresses = HubAddresses::new(RestHubTransport::prepare(client).expect("client"))
        .expect("addresses")
        .with_selector_clock(clock.clock());
    let target = HubTarget {
        name: "hub-a".to_string(),
        identity: "hub-a".to_string(),
        transport: Arc::new(RestHubTransport::with_addresses(Arc::new(addresses))),
    };
    let resolution = HubResolution {
        choice: HubChoice::Hub(target),
        settings: ReaderSettings {
            hub_timeout,
            fallback_max_age: Duration::from_secs(3600),
        },
    };
    HubViewReader::new(
        Arc::new(move || resolution.clone()),
        device.local.clone(),
        Arc::new(now_ms),
    )
}

fn has(list: &AccountLimitsList, account: &str) -> bool {
    list.accounts.iter().any(|account_| account_.account_id == account)
}

/// The hub's own answer, marked `hub` under the catalog name, with no address
/// anywhere in the view.
fn assert_hub(list: &Viewed<AccountLimitsList>, relays: &[&Relay]) {
    let view = list.view();
    assert_eq!(view.origin, view_origin::HUB, "{view:?}");
    assert_eq!(view.hub.as_deref(), Some("hub-a"));
    assert_eq!(view.reason, None);
    assert!(has(list.value(), HUB_ACCOUNT) && !has(list.value(), LOCAL_ACCOUNT));
    assert_no_address(view, relays);
}

fn assert_no_address(view: &impl serde::Serialize, relays: &[&Relay]) {
    let encoded = serde_json::to_string(view).expect("encode");
    assert!(!encoded.contains("127.0.0"), "{encoded}");
    for relay in relays {
        assert!(!encoded.contains(&relay.at.port().to_string()), "{encoded}");
    }
}

/// The local copy, marked `local_fallback` with `reason`.
fn assert_fallback(list: &Viewed<AccountLimitsList>, reason: &str, relays: &[&Relay]) {
    let view = list.view();
    assert_eq!(view.origin, view_origin::LOCAL_FALLBACK, "{view:?}");
    assert_eq!(view.reason.as_deref(), Some(reason), "{view:?}");
    assert_eq!(view.hub.as_deref(), Some("hub-a"));
    assert!(has(list.value(), LOCAL_ACCOUNT) && !has(list.value(), HUB_ACCOUNT));
    assert_no_address(view, relays);
}

async fn next_frame(
    events: &mut futures::stream::BoxStream<'static, StreamFrame>,
    within: Duration,
) -> StreamFrame {
    tokio::time::timeout(within, events.next())
        .await
        .expect("a frame in time")
        .expect("the stream goes on")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The primary refuses the connection: the reader reads the hub through the
/// fallback within `hub-timeout`, and the answer is the hub's (`origin:
/// hub`, no banner), on every read route.
#[tokio::test]
async fn e2e_al49_a_refused_primary_is_served_by_the_fallback_as_the_hub() {
    let hub = start_hub().await;
    let device = device().await;
    let (primary, mut fallback) = relays(&hub).await;
    fallback.set(Mode::Forward).await;
    let reader = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let started = Instant::now();
    let list = reader
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the hub's list");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_hub(&list, &[&primary, &fallback]);
    assert!(reader.outage().is_none());
    let account = reader.account(HUB_ACCOUNT, ReadMode::Hub).await.expect("one account");
    assert_eq!(account.view().origin, view_origin::HUB);
    let history = reader
        .history(
            HUB_ACCOUNT,
            &AccountLimitHistoryQuery {
                window_kind: Some("rolling_5h".to_string()),
                ..AccountLimitHistoryQuery::default()
            },
            ReadMode::Hub,
        )
        .await
        .expect("the hub's history");
    assert_eq!(history.view().origin, view_origin::HUB);
    assert!(fallback.accepted() >= 1);
    hub.shutdown();
}

/// An address whose connection is never established: a loopback listener
/// with an accept queue of one, filled and never accepted, so the kernel
/// drops every further SYN and a connect waits (a dropped route, a host that
/// is off the network). Held until dropped.
struct Blackhole {
    _listener: tokio::net::TcpListener,
    _filling: Vec<std::net::TcpStream>,
}

async fn blackhole(at: SocketAddr) -> Blackhole {
    let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
    socket.bind(at).expect("bind the blackhole");
    let listener = socket.listen(0).expect("listen");
    let mut filling = Vec::new();
    for _ in 0..16 {
        match std::net::TcpStream::connect_timeout(&at, Duration::from_millis(300)) {
            Ok(stream) => filling.push(stream),
            Err(_) => {
                return Blackhole {
                    _listener: listener,
                    _filling: filling,
                };
            }
        }
    }
    panic!("the blackhole's accept queue never filled");
}

/// The primary never completes the connection: the per-address cap bounds
/// connection establishment, so the walk moves on to the fallback after the
/// cap, well inside `hub-timeout`.
#[tokio::test]
async fn e2e_al49_a_primary_that_never_connects_moves_on_within_the_cap() {
    let hub = start_hub().await;
    let device = device().await;
    let (primary, mut fallback) = relays(&hub).await;
    let _hole = blackhole(primary.at).await;
    fallback.set(Mode::Forward).await;
    let reader = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let started = Instant::now();
    let list = reader
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the hub's list");
    let waited = started.elapsed();
    assert_hub(&list, &[&primary, &fallback]);
    let cap = ah_config_types::server::DEFAULT_ADDRESS_ATTEMPT_CAP;
    assert!(
        waited >= cap && waited < cap + Duration::from_millis(1000),
        "the unreachable primary cost {waited:?}"
    );
    assert!(fallback.accepted() >= 1);
    hub.shutdown();
}

/// A hub slower than the per-address cap to send its response headers
/// (1.5 s against the 1 s cap) on a multi-address entry: the address that
/// accepted the connection owns the rest of `hub-timeout`. The read, the
/// one-account read and the stream are the hub's, from `url`; there is no
/// outage, and the fallback is never contacted (with the fallback down, a
/// failover would have been an outage).
#[tokio::test]
async fn e2e_al49_a_hub_slower_than_the_cap_is_not_an_outage_or_a_failover() {
    let hub = start_hub().await;
    let device = device().await;
    let (mut primary, mut fallback) = relays(&hub).await;
    let slow = Duration::from_millis(1500);
    primary.set(Mode::Slow(slow)).await;
    let reader = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    // The fallback is down: moving on would end the read in an outage.
    let started = Instant::now();
    let list = reader
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the hub's list");
    assert!(started.elapsed() >= slow, "{:?}", started.elapsed());
    assert_hub(&list, &[&primary, &fallback]);
    assert!(reader.outage().is_none());

    // The fallback up, and a stream on a new client (its own connection,
    // so its headers are held back too): still no failover.
    fallback.set(Mode::Forward).await;
    let streaming = self::reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let started = Instant::now();
    let mut events = streaming.events(AccountLimitsQuery::default(), ReadMode::Hub);
    match next_frame(&mut events, Duration::from_secs(10)).await {
        StreamFrame::Snapshot(snapshot) => assert_hub(&snapshot, &[&primary, &fallback]),
        other => panic!("{other:?}"),
    }
    assert!(started.elapsed() >= slow, "{:?}", started.elapsed());
    assert!(streaming.outage().is_none());
    assert_eq!(fallback.accepted(), 0, "a slow answer is not a failover");
    assert!(primary.accepted() >= 2, "{}", primary.accepted());
    hub.shutdown();
}

/// The primary answers `401`: an answer, so the reader serves its marked
/// copy as `refused` and never tries the fallback; a `421` moves on.
#[tokio::test]
async fn e2e_al49_a_401_is_a_refusal_and_only_a_421_moves_on() {
    let hub = start_hub().await;
    let device = device().await;
    let (mut primary, mut fallback) = relays(&hub).await;
    primary.set(Mode::Status(401)).await;
    fallback.set(Mode::Forward).await;
    let reader_401 = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let list = reader_401
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the fallback");
    assert_fallback(&list, view_reason::REFUSED, &[&primary, &fallback]);
    assert_eq!(
        fallback.accepted(),
        0,
        "a 401 is never retried at another address"
    );

    primary.set(Mode::Down).await;
    primary.set(Mode::Status(421)).await;
    let reader_421 = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let list = reader_421
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the hub's list");
    assert_hub(&list, &[&primary, &fallback]);
    assert!(fallback.accepted() >= 1, "a 421 moves on to the fallback");
    hub.shutdown();
}

/// Every address refuses: the local copy, with the multi-address reason,
/// at once. A single-address entry keeps its AL40 reason.
#[tokio::test]
async fn e2e_al49_every_address_down_is_all_addresses_unreachable() {
    let hub = start_hub().await;
    let device = device().await;
    let (primary, fallback) = relays(&hub).await;
    let reader_all = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let started = Instant::now();
    let list = reader_all
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the fallback");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_fallback(
        &list,
        view_reason::ALL_ADDRESSES_UNREACHABLE,
        &[&primary, &fallback],
    );

    let reader_one = reader(
        &[primary.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let list = reader_one
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the fallback");
    assert_fallback(&list, view_reason::UNREACHABLE, &[&primary]);
    hub.shutdown();
}

/// The primary accepts and never answers: it owns the whole deadline (the
/// cap bounds connecting only), the deadline runs out, which is its own
/// reason, and the fallback is never contacted (all addresses name one hub,
/// which accepted the request). A single hung address keeps its AL40 reason
/// and its whole deadline.
#[tokio::test]
async fn e2e_al49_slow_addresses_exhaust_the_deadline() {
    let hub = start_hub().await;
    let device = device().await;
    let (mut primary, mut fallback) = relays(&hub).await;
    primary.set(Mode::Hang).await;
    fallback.set(Mode::Hang).await;
    let timeout = Duration::from_millis(1500);
    let reader_all = reader(
        &[primary.url(), fallback.url()],
        timeout,
        &device,
        &SkewedClock::default(),
    );
    let started = Instant::now();
    let list = reader_all
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the fallback");
    let waited = started.elapsed();
    assert_fallback(
        &list,
        view_reason::ALL_ADDRESSES_TIMEOUT,
        &[&primary, &fallback],
    );
    assert!(
        waited >= timeout && waited < timeout + Duration::from_millis(1000),
        "{waited:?}"
    );
    assert_eq!((primary.accepted(), fallback.accepted()), (1, 0));

    let reader_one = reader(&[primary.url()], timeout, &device, &SkewedClock::default());
    let started = Instant::now();
    let list = reader_one
        .list(&AccountLimitsQuery::default(), ReadMode::Hub)
        .await
        .expect("the fallback");
    let waited = started.elapsed();
    assert_fallback(&list, view_reason::TIMEOUT, &[&primary]);
    assert!(waited >= timeout, "{waited:?}");
    hub.shutdown();
}

/// A stream opened on the fallback stays open past the deadline: the
/// resolver's deadline covers connecting up to the headers, and a reading
/// recorded long after it still arrives on the same stream, with no `view`
/// change.
#[tokio::test]
async fn e2e_al49_a_stream_on_the_fallback_outlives_the_deadline() {
    let hub = start_hub().await;
    let device = device().await;
    let (primary, mut fallback) = relays(&hub).await;
    fallback.set(Mode::Forward).await;
    let timeout = Duration::from_secs(1);
    let reader = reader(
        &[primary.url(), fallback.url()],
        timeout,
        &device,
        &SkewedClock::default(),
    );
    let mut events = reader.events(AccountLimitsQuery::default(), ReadMode::Hub);
    match next_frame(&mut events, Duration::from_secs(10)).await {
        StreamFrame::Snapshot(snapshot) => assert_hub(&snapshot, &[&primary, &fallback]),
        other => panic!("{other:?}"),
    }
    tokio::time::sleep(3 * timeout).await;
    record(&hub.db, &reading(HUB_DEVICE, HUB_ACCOUNT, 56.0, "later")).await;
    loop {
        match next_frame(&mut events, Duration::from_secs(10)).await {
            StreamFrame::WindowUpdated(update) if update.account_id == HUB_ACCOUNT => break,
            StreamFrame::View(view) => panic!("the stream changed its view: {view:?}"),
            StreamFrame::Snapshot(snapshot) => assert_hub(&snapshot, &[&primary, &fallback]),
            _ => {}
        }
    }
    assert_eq!(fallback.accepted(), 1, "one connection, never reopened");
    hub.shutdown();
}

/// The fallback serving a stream dies while `url` has recovered: the
/// reconnect starts the order again at `url`, and the dead fallback is not
/// tried first.
#[tokio::test]
async fn e2e_al49_a_reconnect_after_the_streams_address_dies_restarts_from_url() {
    let hub = start_hub().await;
    let device = device().await;
    let (mut primary, mut fallback) = relays(&hub).await;
    fallback.set(Mode::Forward).await;
    let reader = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &SkewedClock::default(),
    );
    let mut events = reader.events(AccountLimitsQuery::default(), ReadMode::Hub);
    match next_frame(&mut events, Duration::from_secs(10)).await {
        StreamFrame::Snapshot(snapshot) => assert_hub(&snapshot, &[&primary, &fallback]),
        other => panic!("{other:?}"),
    }
    // `url` recovers; the fallback's connection dies and from now on it
    // accepts and never answers.
    primary.set(Mode::Forward).await;
    fallback.set(Mode::Hang).await;
    fallback.kill_connections();
    fallback.reset_count();
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut views = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match next_frame(&mut events, left).await {
            StreamFrame::View(view) => views.push(view.origin.clone()),
            StreamFrame::Snapshot(snapshot) if snapshot.view().origin == view_origin::HUB => {
                assert_hub(&snapshot, &[&primary, &fallback]);
                break;
            }
            _ => {}
        }
    }
    assert!(primary.accepted() >= 1, "the reconnect reached url");
    assert_eq!(
        fallback.accepted(),
        0,
        "the dead fallback was tried before url (views {views:?})"
    );
    hub.shutdown();
}

/// While the fallback serves, `url` is re-probed once the resolver's
/// re-probe interval has passed (on the resolver's clock, moved forward
/// here), and used again once it answers.
#[tokio::test]
async fn e2e_al49_the_reprobe_returns_to_url_when_it_recovers() {
    let hub = start_hub().await;
    let device = device().await;
    let (mut primary, mut fallback) = relays(&hub).await;
    fallback.set(Mode::Forward).await;
    let clock = SkewedClock::default();
    let reader = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(3),
        &device,
        &clock,
    );
    let query = AccountLimitsQuery::default();
    let list = reader.list(&query, ReadMode::Hub).await.expect("through the fallback");
    assert_hub(&list, &[&primary, &fallback]);

    // `url` recovers; before the interval the sticky fallback serves.
    primary.set(Mode::Forward).await;
    primary.reset_count();
    clock.advance(DEFAULT_REPROBE_INTERVAL / 2);
    let list = reader.list(&query, ReadMode::Hub).await.expect("through the fallback");
    assert_hub(&list, &[&primary, &fallback]);
    assert_eq!(
        primary.accepted(),
        0,
        "the fallback is sticky until the re-probe"
    );

    // After the interval `url` is tried first, answers, and is used again.
    clock.advance(DEFAULT_REPROBE_INTERVAL);
    let list = reader.list(&query, ReadMode::Hub).await.expect("through url");
    assert_hub(&list, &[&primary, &fallback]);
    assert_eq!(primary.accepted(), 1, "url was re-probed");
    fallback.reset_count();
    fallback.kill_connections();
    let list = reader.list(&query, ReadMode::Hub).await.expect("through url");
    assert_hub(&list, &[&primary, &fallback]);
    assert_eq!(fallback.accepted(), 0, "url is used again");
    hub.shutdown();
}

/// The sticky fallback accepts the connection and then hangs, while `url`
/// has recovered. The read runs into its deadline (`all_addresses_timeout`),
/// and that attempt's address is reported as failed: the outage's probe
/// walks from `url`, which answers, and the outage ends without the hung
/// fallback being asked again. (Were the hung address left sticky, every
/// probe would ask it first and the outage would never end.)
#[tokio::test]
async fn e2e_al49_a_deadline_at_the_sticky_fallback_sends_the_next_walk_to_url() {
    let hub = start_hub().await;
    let device = device().await;
    let (mut primary, mut fallback) = relays(&hub).await;
    fallback.set(Mode::Forward).await;
    let reader = reader(
        &[primary.url(), fallback.url()],
        Duration::from_secs(1),
        &device,
        &SkewedClock::default(),
    );
    let query = AccountLimitsQuery::default();
    let list = reader.list(&query, ReadMode::Hub).await.expect("through the fallback");
    assert_hub(&list, &[&primary, &fallback]);

    // `url` recovers; the fallback's open connection dies, and from now on
    // it accepts and never answers. The client notices the closed pooled
    // connection before the next read.
    primary.set(Mode::Forward).await;
    fallback.set(Mode::Hang).await;
    fallback.kill_connections();
    tokio::time::sleep(Duration::from_millis(300)).await;
    fallback.reset_count();
    primary.reset_count();
    let list = reader.list(&query, ReadMode::Hub).await.expect("the local copy");
    assert_fallback(
        &list,
        view_reason::ALL_ADDRESSES_TIMEOUT,
        &[&primary, &fallback],
    );
    assert_eq!(
        (primary.accepted(), fallback.accepted()),
        (0, 1),
        "the sticky fallback was asked"
    );

    // The outage's probe (1 s after the failure) walks from `url`.
    let until = Instant::now() + Duration::from_secs(10);
    while reader.outage().is_some() {
        assert!(Instant::now() < until, "the outage never ended");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let list = reader.list(&query, ReadMode::Hub).await.expect("through url");
    assert_hub(&list, &[&primary, &fallback]);
    assert!(primary.accepted() >= 1, "url answered");
    assert_eq!(
        fallback.accepted(),
        1,
        "the hung fallback was not asked again"
    );
    hub.shutdown();
}
