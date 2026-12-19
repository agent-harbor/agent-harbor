// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet Balance endpoint skeleton: `GET /api/v1/fleet/balance` and the
//! `balance` events of `GET /api/v1/fleet/events`
//! (`specs/Fleet-Balance/Balance-Model.md`, Interfaces and Snapshot additions).
//!
//! These tests publish the shared scripted snapshots
//! (`fixtures/fleet-balance/snapshots/`) through the server's snapshot seam
//! ([`fleet_balance_channel`]) and read them back over HTTP from a real server
//! on a loopback port, as the tray popup and the WebUI do. The seam is the
//! production one, not a stand-in: the aggregator publishes into the same
//! per-organization channels (FBAL-M2; its own tests are in
//! `fleet_balance_live.rs`). Since FBAL-M2 a snapshot is published for one
//! organization; these single-user servers read the one fleet's, kept under
//! [`ORG`].
//!
//! The rest of the server state comes from [`MockServerDependencies`], as in
//! `tenant_isolation.rs`'s tray-metrics tests: its mock task controller and
//! session store are never reached by these two handlers, and it is the
//! crate's cheapest complete `AppState` that a test may then modify (here, to
//! install the balance source) before the server starts.
//!
//! Both routes are data endpoints of the `account-limits` source
//! (SDS-AREQ5, `ah_rest_server::data_auth::data_endpoint_sources`), so every
//! read here carries a GUI token minted from the server's own `UiAuth` store,
//! the store the daemon's control socket mints into (as
//! `data_endpoint_auth.rs` does); the control socket's peer checks are tested
//! against a real daemon in `crates/ah-cli/tests/daemon_rest.rs`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_rest_api_contract::fleet_balance::{
    AccountRow, AccountVerdict, BALANCE_EVENT, ExecutorOwnership, ExecutorRow, FLEET_BALANCE_PATH,
    FLEET_EVENTS_PATH, FleetBalanceSnapshot, HostRoomStatus,
};
use ah_rest_server::{
    Server, ServerConfig,
    config::AcpConfig,
    data_auth::UiCredentialKind,
    fleet_balance::{FleetBalancePublisher, FleetBalanceSource, fleet_balance_channel},
    mock_dependencies::MockServerDependencies,
};
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// The organization a single-user server keeps its one fleet's snapshot under
/// (`ah_rest_server::fleet_balance::balance_org`).
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;

/// How long any one wait on the server may take before the test fails.
const WAIT: Duration = Duration::from_secs(20);

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-fleet-balance-skeleton-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fleet-balance/snapshots")
        .join(name)
}

/// A shared snapshot fixture, as the contract type and as raw JSON.
fn fixture(name: &str) -> (FleetBalanceSnapshot, Value) {
    let path = fixture_path(name);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let snapshot = serde_json::from_str(&text).expect("fixture is a FleetBalanceSnapshot");
    // Compared through the contract type's own serialization, so `14` in a
    // fixture and `14.0` on the wire are the same number.
    let value = serde_json::to_value(&snapshot).expect("serialize the fixture");
    (snapshot, value)
}

/// A server on a loopback port, stopped when dropped.
struct TestServer {
    base_url: String,
    /// The `Authorization` value of a GUI token minted from the server's
    /// `UiAuth` store: both routes are data endpoints of the
    /// `account-limits` source (SDS-AREQ5), which a single-user server with
    /// no REST credential serves only to a UI or session credential.
    ui_authorization: String,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    /// Starts a server whose balance source is `source` (`None`: none
    /// configured).
    ///
    /// Boxed: the construction future (the mock dependencies, the whole
    /// `AppState`, `Server::with_state`) is tens of KiB, and a debug build
    /// copies it into every enclosing `async fn` frame. Held inline it
    /// overflows the 2 MiB stack a `#[tokio::test]` polls on (as
    /// `RestHarness::start_inner` documents).
    async fn start(source: Option<FleetBalanceSource>) -> Self {
        Box::pin(Self::start_unboxed(source)).await
    }

    async fn start_unboxed(source: Option<FleetBalanceSource>) -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let mut state = deps.into_state();
        state.fleet_balance = source;
        let ui_authorization = format!(
            "AhUiToken {}",
            state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint a GUI token")
        );
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let server = Self {
            base_url,
            ui_authorization,
            handle,
        };
        server.wait_for_health().await;
        server
    }

    /// A server with a configured source and its publisher.
    async fn with_source() -> (Self, FleetBalancePublisher) {
        let (publisher, source) = fleet_balance_channel();
        (Self::start(Some(source)).await, publisher)
    }

    async fn wait_for_health(&self) {
        let client = Client::new();
        let url = format!("{}/api/v1/healthz", self.base_url);
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Ok(response) = client.get(&url).send().await {
                if response.status().is_success() {
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server not healthy at {url}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn url(&self, path_and_query: &str) -> String {
        format!("{}{path_and_query}", self.base_url)
    }

    /// [`get_json`] with the GUI token.
    async fn get_json(&self, url: &str, log: &mut TestLog) -> (StatusCode, String, Value) {
        get_json(url, Some(&self.ui_authorization), log).await
    }

    /// [`subscribe`] with the GUI token.
    async fn subscribe(&self, url: &str) -> mpsc::UnboundedReceiver<Frame> {
        subscribe(url, &self.ui_authorization).await
    }
}

/// A response's status, `Content-Type` and JSON body, sent with
/// `authorization` (none when `None`).
async fn get_json(
    url: &str,
    authorization: Option<&str>,
    log: &mut TestLog,
) -> (StatusCode, String, Value) {
    let mut request = Client::new().get(url);
    if let Some(authorization) = authorization {
        request = request.header(reqwest::header::AUTHORIZATION, authorization);
    }
    let response = request.send().await.expect("send request");
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let text = response.text().await.expect("read body");
    log.record(format!("GET {url} -> {status} {content_type}: {text}"));
    let body = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, content_type, body)
}

/// Asserts an RFC 9457 problem document with `status` whose type URI
/// contains `type_part`.
fn assert_problem(
    (status, content_type, body): &(StatusCode, String, Value),
    expected: StatusCode,
    type_part: &str,
) {
    assert_eq!(*status, expected, "status; body {body}");
    assert_eq!(content_type, "application/problem+json", "content type");
    assert_eq!(
        body["status"],
        expected.as_u16(),
        "problem status member: {body}"
    );
    let problem_type = body["type"].as_str().unwrap_or_default();
    assert!(
        problem_type.contains(type_part),
        "problem type {problem_type:?} names {type_part}"
    );
    assert!(
        body["title"].as_str().is_some_and(|t| !t.is_empty()),
        "problem title: {body}"
    );
}

/// One SSE frame: its event name and its JSON data.
#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

/// Opens the fleet event stream and forwards each frame with JSON data.
/// Keep-alive comments carry no data and are dropped.
async fn subscribe(url: &str, authorization: &str) -> mpsc::UnboundedReceiver<Frame> {
    let response = Client::new()
        .get(url)
        .header(reqwest::header::AUTHORIZATION, authorization)
        .send()
        .await
        .expect("open the stream");
    assert_eq!(response.status(), StatusCode::OK, "the event stream opens");
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "content type {content_type}"
    );
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..end + 2).collect();
                let mut event = "message".to_string();
                let mut data = String::new();
                for line in String::from_utf8_lossy(&frame).lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = name.trim().to_string();
                    } else if let Some(payload) = line.strip_prefix("data:") {
                        data.push_str(payload.trim_start());
                    }
                }
                if let Ok(data) = serde_json::from_str::<Value>(&data) {
                    if tx.send(Frame { event, data }).is_err() {
                        return;
                    }
                }
            }
        }
    });
    rx
}

async fn next_frame(stream: &mut mpsc::UnboundedReceiver<Frame>, log: &mut TestLog) -> Frame {
    let frame = tokio::time::timeout(WAIT, stream.recv())
        .await
        .expect("a frame within the wait")
        .expect("the stream is open");
    log.record(format!("SSE {}: {}", frame.event, frame.data));
    frame
}

/// A fixture with both breakdown arrays filled in, as a source that computes
/// them may hold.
fn with_breakdown(mut snapshot: FleetBalanceSnapshot) -> FleetBalanceSnapshot {
    snapshot.accounts = Some(vec![AccountRow {
        account: "acc_01JD0000000000000000000001".into(),
        sessions: 12.5,
        verdict: AccountVerdict::Surplus,
    }]);
    snapshot.executors = Some(vec![ExecutorRow {
        executor: "linux-1".into(),
        sessions: 4.0,
        verdict: HostRoomStatus::Room,
        ownership: ExecutorOwnership::Owned,
    }]);
    snapshot
}

#[tokio::test]
async fn balance_without_a_source_is_not_implemented() {
    let mut log = TestLog::new("no-source");
    let server = TestServer::start(None).await;
    let response = server.get_json(&server.url(FLEET_BALANCE_PATH), &mut log).await;
    assert_problem(&response, StatusCode::NOT_IMPLEMENTED, "not-computed");
}

#[tokio::test]
async fn balance_before_the_first_snapshot_is_not_implemented() {
    let mut log = TestLog::new("no-snapshot");
    let (server, _publisher) = TestServer::with_source().await;
    let response = server.get_json(&server.url(FLEET_BALANCE_PATH), &mut log).await;
    assert_problem(&response, StatusCode::NOT_IMPLEMENTED, "not-computed");
}

#[tokio::test]
async fn balance_serves_the_published_snapshot() {
    let mut log = TestLog::new("served");
    let (server, publisher) = TestServer::with_source().await;
    let (snapshot, expected) = fixture("backlog-binding.json");
    publisher.publish(ORG, snapshot);
    let (status, content_type, body) =
        server.get_json(&server.url(FLEET_BALANCE_PATH), &mut log).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        content_type.starts_with("application/json"),
        "content type {content_type}"
    );
    assert_eq!(body, expected);

    // A later publish replaces it.
    let (snapshot, expected) = fixture("compute-binding.json");
    publisher.publish(ORG, snapshot);
    let (_, _, body) = server.get_json(&server.url(FLEET_BALANCE_PATH), &mut log).await;
    assert_eq!(body, expected);
}

#[tokio::test]
async fn balance_detail_selects_the_breakdown_arrays() {
    let mut log = TestLog::new("detail");
    let (server, publisher) = TestServer::with_source().await;
    let (snapshot, _) = fixture("compute-binding.json");
    let full = with_breakdown(snapshot);
    let full_json = serde_json::to_value(&full).expect("serialize");
    publisher.publish(ORG, full);

    // Without detail both arrays are absent, though the source has them.
    let (status, _, body) = server.get_json(&server.url(FLEET_BALANCE_PATH), &mut log).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.get("accounts").is_none() && body.get("executors").is_none(),
        "{body}"
    );

    let only = |key: &str| {
        let mut value = full_json.clone();
        value.as_object_mut().expect("object").remove(key);
        value
    };
    let path = |detail: &str| server.url(&format!("{FLEET_BALANCE_PATH}?detail={detail}"));
    let (_, _, accounts) = server.get_json(&path("accounts"), &mut log).await;
    assert_eq!(accounts, only("executors"));
    let (_, _, executors) = server.get_json(&path("executors"), &mut log).await;
    assert_eq!(executors, only("accounts"));
    let (status, _, both) = server.get_json(&path("accounts,executors"), &mut log).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(both, full_json);
}

#[tokio::test]
async fn balance_refuses_an_unknown_detail() {
    let mut log = TestLog::new("bad-detail");
    let (server, publisher) = TestServer::with_source().await;
    publisher.publish(ORG, fixture("balanced.json").0);
    for detail in ["machines", "accounts,", "accounts,sessions", ""] {
        let url = server.url(&format!("{FLEET_BALANCE_PATH}?detail={detail}"));
        let response = server.get_json(&url, &mut log).await;
        assert_problem(&response, StatusCode::BAD_REQUEST, "invalid-detail");
    }
}

/// A repeated `detail` key and a malformed escape are refused with the same
/// problem document as an unknown value, not with the query extractor's
/// plain-text `400`; a percent-encoded comma is still one valid value.
#[tokio::test]
async fn balance_refuses_a_repeated_or_malformed_detail_with_a_problem() {
    let mut log = TestLog::new("bad-detail-shape");
    let (server, publisher) = TestServer::with_source().await;
    publisher.publish(ORG, with_breakdown(fixture("balanced.json").0));
    for query in [
        "detail=accounts&detail=executors",
        "detail=%ZZ",
        "detail=%E9",
    ] {
        let url = server.url(&format!("{FLEET_BALANCE_PATH}?{query}"));
        let response = server.get_json(&url, &mut log).await;
        assert_problem(&response, StatusCode::BAD_REQUEST, "invalid-detail");
    }
    let url = server.url(&format!("{FLEET_BALANCE_PATH}?detail=accounts%2Cexecutors"));
    let (status, _, body) = server.get_json(&url, &mut log).await;
    assert_eq!(status, StatusCode::OK, "body {body}");
    assert!(body.get("accounts").is_some() && body.get("executors").is_some());
}

#[tokio::test]
async fn events_without_a_source_are_not_implemented() {
    let mut log = TestLog::new("events-no-source");
    let server = TestServer::start(None).await;
    let response = server.get_json(&server.url(FLEET_EVENTS_PATH), &mut log).await;
    assert_problem(&response, StatusCode::NOT_IMPLEMENTED, "not-computed");
}

/// The sample interval of [`events_send_state_changes_at_once_and_the_rest_once_per_interval`].
/// Four seconds: long enough that a state change answered within half of it
/// cannot be the throttle's trailing edge even on a loaded host (an event on
/// loopback takes milliseconds), short enough to keep the test brief.
const EVENT_INTERVAL: Duration = Duration::from_secs(4);

/// `fixture`, declaring [`EVENT_INTERVAL`] and computed `seconds` after the
/// fixture's own `at` (so a republished snapshot differs), with its JSON.
fn fixture_at(name: &str, seconds: i64) -> (FleetBalanceSnapshot, Value) {
    let (mut snapshot, _) = fixture(name);
    snapshot.sample_interval_seconds =
        u32::try_from(EVENT_INTERVAL.as_secs()).expect("the interval fits");
    snapshot.at += chrono::Duration::seconds(seconds);
    let value = serde_json::to_value(&snapshot).expect("serialize the fixture");
    (snapshot, value)
}

/// The rate of `balance` events (Balance-Model.md, Interfaces): the current
/// snapshot on connect; a state change at once, though the last event was
/// just sent; an unchanged state republished within the interval not at
/// once, but its newest snapshot when the interval ends.
#[tokio::test]
async fn events_send_state_changes_at_once_and_the_rest_once_per_interval() {
    let mut log = TestLog::new("events");
    let (server, publisher) = TestServer::with_source().await;
    // The first carries both arrays: the balance event never does.
    let (first, first_json) = fixture_at("backlog-binding.json", 0);
    publisher.publish(ORG, with_breakdown(first));

    let mut stream = server.subscribe(&server.url(FLEET_EVENTS_PATH)).await;
    let frame = next_frame(&mut stream, &mut log).await;
    assert_eq!(frame.event, BALANCE_EVENT);
    assert_eq!(
        frame.data, first_json,
        "the current snapshot, without the detail arrays"
    );

    // A state change, right after the first event.
    let (second, second_json) = fixture_at("compute-binding.json", 1);
    let published = tokio::time::Instant::now();
    publisher.publish(ORG, second);
    let frame = next_frame(&mut stream, &mut log).await;
    let sent = tokio::time::Instant::now();
    assert_eq!(frame.event, BALANCE_EVENT);
    assert_eq!(frame.data, second_json);
    assert!(
        sent - published < EVENT_INTERVAL / 2,
        "a state change is sent at once, not held for the interval: {:?}",
        sent - published
    );

    // The same state republished: held back, and only the newest is sent.
    // The republishes are sampled within the interval by their own `at` too
    // (at most 3 s after the last event's, of a 4 s interval): a snapshot
    // sampled a whole interval later is the next periodic sample, which the
    // stream sends at once (`handlers::fleet_balance::is_next_sample`).
    let mut newest = Value::Null;
    for n in 2..=4 {
        let (again, again_json) = fixture_at("compute-binding.json", n);
        publisher.publish(ORG, again);
        newest = again_json;
    }
    let quiet = tokio::time::timeout_at(sent + EVENT_INTERVAL / 2, stream.recv()).await;
    assert!(
        quiet.is_err(),
        "an unchanged state was sent within the interval: {quiet:?}"
    );
    let frame = next_frame(&mut stream, &mut log).await;
    assert_eq!(frame.event, BALANCE_EVENT);
    assert_eq!(
        frame.data, newest,
        "the trailing event carries the newest snapshot"
    );
    assert!(
        tokio::time::timeout(EVENT_INTERVAL * 2, stream.recv()).await.is_err(),
        "the republished snapshots are sent once, not once each"
    );
}

#[tokio::test]
async fn events_wait_for_the_first_snapshot() {
    let mut log = TestLog::new("events-wait");
    let (server, publisher) = TestServer::with_source().await;
    let mut stream = server.subscribe(&server.url(FLEET_EVENTS_PATH)).await;
    // Nothing to send yet: no frame, and the stream stays open.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), stream.recv()).await.is_err(),
        "no frame before a snapshot is published"
    );
    let (snapshot, expected) = fixture("two-binding.json");
    publisher.publish(ORG, snapshot);
    let frame = next_frame(&mut stream, &mut log).await;
    assert_eq!(frame.event, BALANCE_EVENT);
    assert_eq!(frame.data, expected);
}

/// SDS-AREQ5: the balance names every account of the fleet (its rows, and
/// the accounts whose quota resets unused), which is the `account-limits`
/// source's data, so both routes refuse a single-user server's
/// uncredentialed caller, as `GET /api/v1/account-limits` does, with the
/// `401` `data-auth-required` problem and nothing of the snapshot; a GUI
/// token reads them. A forged GUI token and a REST scheme the server has no
/// credential for are refused too.
#[tokio::test]
async fn balance_and_events_refuse_an_uncredentialed_caller() {
    let mut log = TestLog::new("data-endpoint");
    let (server, publisher) = TestServer::with_source().await;
    publisher.publish(ORG, with_breakdown(fixture("balanced.json").0));
    for path in [
        format!("{FLEET_BALANCE_PATH}?detail=accounts"),
        FLEET_EVENTS_PATH.to_string(),
    ] {
        let url = server.url(&path);
        for authorization in [
            None,
            Some("AhUiToken not-a-minted-token"),
            Some("ApiKey invented-key"),
        ] {
            let (status, _, body) = get_json(&url, authorization, &mut log).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{path} with {authorization:?}: {body}"
            );
            assert!(
                body["type"].as_str().is_some_and(|t| t.ends_with("/data-auth-required")),
                "{path} with {authorization:?}: {body}"
            );
            assert!(
                !body.to_string().contains("acc_01JD"),
                "{path}: no account leaks: {body}"
            );
        }
    }
    let (status, _, body) = server
        .get_json(
            &server.url(&format!("{FLEET_BALANCE_PATH}?detail=accounts")),
            &mut log,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["accounts"].is_array(),
        "the GUI token reads the rows: {body}"
    );
    let mut stream = server.subscribe(&server.url(FLEET_EVENTS_PATH)).await;
    let frame = next_frame(&mut stream, &mut log).await;
    assert_eq!(frame.event, BALANCE_EVENT);
}
