// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CACP-M1 verification of the daemon's cloud capture pipeline
//! (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ1, CACP-AREQ2,
//! CACP-AREQ4, CACP-AREQ5, CACP-D2..D4;
//! `milestones/2026-12-17-Cloud-Session-Event-Capture.milestones.org`,
//! CACP-M1 tests `cacp_registry_dedup_cursor_and_single_observer_fanout` and
//! `cacp_degraded_fidelity_emits_explicit_observation`).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`, a
//! real SQLite database and a real recordings directory, with an operator
//! API key) is served on loopback TCP and driven over plain HTTP: attaches
//! and detaches through `POST /api/v1/cloud/sessions/{attach,detach}`, and
//! the captured events read back from `GET /api/v1/sessions/{id}/events`
//! (SSE) and from the session's `events.ahr` on disk.
//!
//! # Mocks
//!
//! * **The provider** is a scripted `CloudCaptureDriver` installed in the
//!   server's registry: no cloud service is contacted. Its streams play
//!   invented events, fail with the transport errors a real tier reports
//!   (HTTP 401, selector drift), or block, gated by the test. It counts the
//!   observers it opens and how many are open at once, which is what the
//!   single-observer assertions read. Everything downstream of the driver
//!   (scrubbing, deduplication, normalization, the cursor file, the session
//!   store, `events.ahr`, SSE) is the real code.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::capture::{
    CaptureCursor, CaptureError, CaptureErrorKind, CaptureTarget, CaptureTransportTier,
    CapturedCloudEvent, CapturedPayload, CloudActivityStatus, CloudCaptureDriver, CloudEventStream,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use async_trait::async_trait;
use failure_log::FailureLog;
use futures::StreamExt;
use reqwest::header;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const API_KEY: &str = "cacp-m1-invented-operator-api-key";
const WAIT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// The scripted provider
// ---------------------------------------------------------------------------

/// One step of a scripted stream.
#[derive(Clone)]
enum Step {
    /// Yield this event.
    Event(CapturedPayload, &'static str),
    /// Wait until the test's gate reaches this value.
    Gate(u64),
    /// Fail this tier.
    Fail(CaptureErrorKind, &'static str),
    /// The remote session ended.
    End,
    /// Block forever (a live session with nothing new).
    Idle,
}

/// The scripts of one remote session: per tier, one script per open, in
/// order.
type Scripts = HashMap<(String, CaptureTransportTier), VecDeque<Vec<Step>>>;

struct ScriptedDriver {
    tiers: Vec<CaptureTransportTier>,
    scripts: Mutex<Scripts>,
    gate: watch::Receiver<u64>,
    opens: AtomicUsize,
    open_now: Arc<AtomicUsize>,
    max_open: Arc<AtomicUsize>,
}

impl ScriptedDriver {
    fn new(tiers: Vec<CaptureTransportTier>, gate: watch::Receiver<u64>) -> Self {
        Self {
            tiers,
            scripts: Mutex::new(HashMap::new()),
            gate,
            opens: AtomicUsize::new(0),
            open_now: Arc::new(AtomicUsize::new(0)),
            max_open: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn script(&self, external: &str, tier: CaptureTransportTier, steps: Vec<Step>) {
        self.scripts
            .lock()
            .unwrap()
            .entry((external.to_string(), tier))
            .or_default()
            .push_back(steps);
    }
}

struct ScriptedStream {
    service: ServiceId,
    external: String,
    tier: CaptureTransportTier,
    steps: VecDeque<Step>,
    gate: watch::Receiver<u64>,
    open_now: Arc<AtomicUsize>,
}

impl Drop for ScriptedStream {
    fn drop(&mut self) {
        self.open_now.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl CloudEventStream for ScriptedStream {
    fn tier(&self) -> CaptureTransportTier {
        self.tier
    }

    async fn next_event(&mut self) -> Result<Option<CapturedCloudEvent>, CaptureError> {
        loop {
            match self.steps.pop_front() {
                None | Some(Step::End) => return Ok(None),
                Some(Step::Idle) => std::future::pending::<()>().await,
                Some(Step::Fail(kind, message)) => return Err(CaptureError::new(kind, message)),
                Some(Step::Gate(value)) => {
                    let _ = self.gate.wait_for(|current| *current >= value).await;
                }
                Some(Step::Event(payload, id)) => {
                    let seq: u64 =
                        id.trim_start_matches(|c: char| !c.is_ascii_digit()).parse().unwrap_or(0);
                    return Ok(Some(CapturedCloudEvent {
                        service: self.service,
                        external_session_id: self.external.clone(),
                        provider_event_id: id.to_string(),
                        seq,
                        timestamp_ms: 1_766_000_000_000 + seq,
                        transport_tier: self.tier,
                        payload,
                    }));
                }
            }
        }
    }
}

#[async_trait]
impl CloudCaptureDriver for ScriptedDriver {
    fn service(&self) -> ServiceId {
        ServiceId::Cursor
    }

    fn tiers(&self) -> Vec<CaptureTransportTier> {
        self.tiers.clone()
    }

    async fn open(
        &self,
        target: &CaptureTarget,
        tier: CaptureTransportTier,
        _cursor: &CaptureCursor,
    ) -> Result<Box<dyn CloudEventStream>, CaptureError> {
        let steps = self
            .scripts
            .lock()
            .unwrap()
            .get_mut(&(target.external_session_id.clone(), tier))
            .and_then(VecDeque::pop_front)
            .ok_or_else(|| {
                CaptureError::new(CaptureErrorKind::EndpointUnavailable, "no scripted stream")
            })?;
        self.opens.fetch_add(1, Ordering::SeqCst);
        let now = self.open_now.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_open.fetch_max(now, Ordering::SeqCst);
        Ok(Box::new(ScriptedStream {
            service: target.service,
            external: target.external_session_id.clone(),
            tier,
            steps: steps.into(),
            gate: self.gate.clone(),
            open_now: self.open_now.clone(),
        }))
    }
}

fn thought(n: u64) -> Step {
    let id: &'static str = Box::leak(format!("evt-{n}").into_boxed_str());
    Step::Event(
        CapturedPayload::Thought {
            text: format!("event-{n}"),
        },
        id,
    )
}

// ---------------------------------------------------------------------------
// The server and its clients
// ---------------------------------------------------------------------------

struct RunningServer {
    base: String,
    recordings: PathBuf,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    async fn start(driver: Arc<ScriptedDriver>) -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let recordings = temp.path().join("recordings");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("hub.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(recordings.clone()),
            api_key: Some(API_KEY.to_string()),
            ..ServerConfig::default()
        };
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies");
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        state.cloud_capture.install_driver(driver);
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !http
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the server did not become healthy"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base,
            recordings,
            handle,
            _temp: temp,
        }
    }

    async fn post(&self, path: &str, body: Value) -> (reqwest::StatusCode, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1{path}", self.base))
            .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
            .json(&body)
            .send()
            .await
            .expect("post");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn attach(&self, target: &str) -> Value {
        let (status, body) = self
            .post(
                "/cloud/sessions/attach",
                json!({"service": "cursor", "externalIdOrUrl": target}),
            )
            .await;
        assert!(status.is_success(), "attach {target}: {status} {body}");
        body
    }

    async fn detach(&self, target: &str) -> Value {
        let (status, body) = self
            .post(
                "/cloud/sessions/detach",
                json!({"service": "cursor", "externalIdOrUrl": target}),
            )
            .await;
        assert!(status.is_success(), "detach {target}: {status} {body}");
        body
    }

    /// An SSE client of the session's ordinary event stream: every `data:`
    /// payload, parsed, in arrival order.
    async fn subscribe(&self, session_id: &str) -> mpsc::UnboundedReceiver<Value> {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/sessions/{session_id}/events", self.base))
            .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
            .header(header::ACCEPT, "text/event-stream")
            .send()
            .await
            .expect("subscribe");
        assert!(response.status().is_success(), "SSE: {}", response.status());
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(Ok(chunk)) = stream.next().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(end) = buffer.find("\n\n") {
                    let frame: String = buffer.drain(..end + 2).collect();
                    let data: String = frame
                        .lines()
                        .filter_map(|line| line.strip_prefix("data:"))
                        .map(str::trim_start)
                        .collect::<Vec<_>>()
                        .join("\n");
                    if let Ok(value) = serde_json::from_str::<Value>(&data) {
                        if tx.send(value).is_err() {
                            return;
                        }
                    }
                }
            }
        });
        rx
    }

    fn events_ahr(&self, session_id: &str) -> Vec<ah_rest_api_contract::SessionEvent> {
        let path = ah_rest_server::ahr_events::events_ahr_path(&self.recordings, session_id);
        ah_rest_server::ahr_events::reconstruct_session_events(&path).expect("read events.ahr")
    }
}

/// Collect SSE payloads until `done` holds for what was collected.
async fn collect_until(
    rx: &mut mpsc::UnboundedReceiver<Value>,
    done: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done(&seen) {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(value)) => seen.push(value),
            Ok(None) => panic!("the SSE stream closed; saw {seen:#?}"),
            Err(_) => panic!("timed out; saw {seen:#?}"),
        }
    }
    seen
}

/// The thought texts of a list of SSE payloads, in order.
fn thoughts(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter(|v| v["type"] == "thought")
        .filter_map(|v| v["thought"].as_str().map(str::to_owned))
        .collect()
}

fn expected(range: std::ops::RangeInclusive<u64>) -> Vec<String> {
    range.map(|n| format!("event-{n}")).collect()
}

/// The `SessionActivityObservation`s of a list, with parsed payloads.
fn observations(values: &[Value]) -> Vec<(String, Value)> {
    values
        .iter()
        .filter(|v| v["type"] == "session_activity_observation")
        .map(|v| {
            let payload = v["payload"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or(Value::Null);
            (v["name"].as_str().unwrap_or_default().to_string(), payload)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// CACP-M1 `cacp_registry_dedup_cursor_and_single_observer_fanout`.
///
/// Two concurrent attaches and three SSE clients share one upstream
/// observer; the observer is restarted mid-stream (detach, re-attach) and
/// the provider replays events it already sent; every event is written to
/// `events.ahr` once and every client receives the same ordered sequence.
///
/// Vacuity guard: the driver's open-observer high-water mark is exactly 1
/// while three clients each receive all 8 unique events. Negative control:
/// a second remote session opens a second observer (2 at once).
/// Falsifying mutations: make `CursorState::has_recorded` return `false`
/// (the replayed 3..5 appear twice), or claim a new entry on every attach in
/// `CloudCaptureRegistry::attach` (two observers open at once).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cacp_registry_dedup_cursor_and_single_observer_fanout() {
    let mut log = FailureLog::new("cloud_capture", "single_observer_fanout");
    let (gate, gate_rx) = watch::channel(0_u64);
    let driver = Arc::new(ScriptedDriver::new(
        vec![CaptureTransportTier::NativeApi],
        gate_rx,
    ));
    // First observer: waits for the clients, sends 1..5, then idles live.
    let mut first = vec![Step::Gate(1)];
    first.extend((1..=5).map(thought));
    first.push(Step::Idle);
    driver.script("bc-fanout-1", CaptureTransportTier::NativeApi, first);
    // After the restart the provider replays 3..5 before the new 6..8.
    let mut second: Vec<Step> = (3..=8).map(thought).collect();
    second.push(Step::Idle);
    driver.script("bc-fanout-1", CaptureTransportTier::NativeApi, second);
    driver.script(
        "bc-fanout-2",
        CaptureTransportTier::NativeApi,
        vec![Step::Idle],
    );
    let server = RunningServer::start(driver.clone()).await;

    // Two callers attach at once: by id and by URL.
    let (a, b) = tokio::join!(
        server.attach("bc-fanout-1"),
        server.attach("https://cursor.com/agents/bc-fanout-1")
    );
    log.record(format_args!("attaches: {a} {b}"));
    let session_id = a["sessionId"].as_str().expect("session id").to_string();
    assert_eq!(
        b["sessionId"], a["sessionId"],
        "both callers share one session"
    );
    assert_ne!(
        a["joinedExisting"], b["joinedExisting"],
        "exactly one attach started the capture"
    );
    assert_eq!(
        a["eventsUrl"],
        format!("/api/v1/sessions/{session_id}/events")
    );

    let mut clients = Vec::new();
    for _ in 0..3 {
        clients.push(server.subscribe(&session_id).await);
    }
    gate.send(1).expect("release");
    let mut seen: Vec<Vec<Value>> = Vec::new();
    for client in &mut clients {
        seen.push(collect_until(client, |v| thoughts(v).len() >= 5).await);
    }
    assert_eq!(
        driver.opens.load(Ordering::SeqCst),
        1,
        "one upstream observer"
    );

    // Restart the observer mid-stream; the provider replays 3..5.
    assert_eq!(server.detach("bc-fanout-1").await["detached"], true);
    assert_eq!(
        driver.open_now.load(Ordering::SeqCst),
        0,
        "the observer stopped"
    );
    let again = server.attach("bc-fanout-1").await;
    assert_eq!(
        again["sessionId"],
        session_id.as_str(),
        "the same session after restart"
    );
    for (client, so_far) in clients.iter_mut().zip(seen.iter_mut()) {
        let more =
            collect_until(client, |v| thoughts(v).iter().any(|text| text == "event-8")).await;
        so_far.extend(more);
    }
    // Late duplicates would arrive right behind event 8; give them the time.
    tokio::time::sleep(Duration::from_millis(500)).await;
    for (client, so_far) in clients.iter_mut().zip(seen.iter_mut()) {
        while let Ok(value) = client.try_recv() {
            so_far.push(value);
        }
    }
    for (index, values) in seen.iter().enumerate() {
        log.record(format_args!("client {index}: {:?}", thoughts(values)));
        assert_eq!(
            thoughts(values),
            expected(1..=8),
            "client {index} received each event once, in order"
        );
    }
    assert_eq!(thoughts(&seen[0]), thoughts(&seen[1]));
    assert_eq!(thoughts(&seen[1]), thoughts(&seen[2]));

    // The recording holds each event once.
    let recorded: Vec<String> = server
        .events_ahr(&session_id)
        .into_iter()
        .filter_map(|event| match event {
            ah_rest_api_contract::SessionEvent::Thought(t) => {
                Some(String::from_utf8_lossy(&t.thought).into_owned())
            }
            _ => None,
        })
        .collect();
    log.record(format_args!("events.ahr thoughts: {recorded:?}"));
    assert_eq!(
        recorded,
        expected(1..=8),
        "events.ahr holds each event once"
    );

    // The cursor file: atomic, private, and naming every event.
    let cursor_path = server.recordings.join(&session_id).join("cloud-cursor.json");
    let cursor: Value =
        serde_json::from_str(&std::fs::read_to_string(&cursor_path).expect("cursor file"))
            .expect("cursor json");
    log.record(format_args!("cursor: {cursor}"));
    assert_eq!(cursor["cursor"]["highWaterSeq"], 8);
    assert_eq!(cursor["seen"].as_array().map(Vec::len), Some(8));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&cursor_path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the cursor file is private");
    }

    // Vacuity: one observer at a time served three clients.
    assert_eq!(
        driver.max_open.load(Ordering::SeqCst),
        1,
        "never two observers at once"
    );
    assert_eq!(
        driver.opens.load(Ordering::SeqCst),
        2,
        "one per attach generation"
    );

    // Negative control: another remote session gets its own observer.
    let other = server.attach("bc-fanout-2").await;
    assert_ne!(other["sessionId"], session_id.as_str());
    let deadline = tokio::time::Instant::now() + WAIT;
    while driver.open_now.load(Ordering::SeqCst) < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the second observer never opened"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(driver.max_open.load(Ordering::SeqCst), 2);
}

/// CACP-M1 `cacp_degraded_fidelity_emits_explicit_observation`.
///
/// A `browser_cdp` capture loses its login (HTTP 401) in one session and
/// meets selector drift in another; each emits an explicit degraded
/// observation on SSE (and `LoginRequired` on auth loss), steps down to
/// `coarse_poll` and keeps reporting status, with no synthetic tool events.
///
/// Vacuity guard: both the degraded observation and the later `coarse_poll`
/// status observation arrive. Negative control: a healthy `browser_cdp`
/// session emits no degraded observation. Falsifying mutation: in
/// `CloudEventCapture::degrade`, move to the next tier without queueing the
/// `FidelityDegraded` event, and the observation assertions fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cacp_degraded_fidelity_emits_explicit_observation() {
    let mut log = FailureLog::new("cloud_capture", "degraded_fidelity");
    let (gate, gate_rx) = watch::channel(0_u64);
    let tiers = vec![
        CaptureTransportTier::BrowserCdp,
        CaptureTransportTier::CoarsePoll,
    ];
    let driver = Arc::new(ScriptedDriver::new(tiers, gate_rx));
    let message = |text: &str, id: &'static str| {
        Step::Event(CapturedPayload::AssistantMessage { text: text.into() }, id)
    };
    let status =
        |status, id: &'static str| Step::Event(CapturedPayload::StatusChanged { status }, id);
    for (external, failure) in [
        (
            "bc-auth",
            (
                CaptureErrorKind::AuthExpired,
                "HTTP 401 from the session page",
            ),
        ),
        (
            "bc-drift",
            (
                CaptureErrorKind::SelectorDrift,
                "no element matched the turn selector",
            ),
        ),
    ] {
        driver.script(
            external,
            CaptureTransportTier::BrowserCdp,
            vec![
                Step::Gate(1),
                message("working on it", "msg-1"),
                Step::Fail(failure.0, failure.1),
            ],
        );
        driver.script(
            external,
            CaptureTransportTier::CoarsePoll,
            vec![
                status(CloudActivityStatus::Running, "poll-2"),
                status(CloudActivityStatus::Completed, "poll-3"),
                Step::End,
            ],
        );
    }
    driver.script(
        "bc-healthy",
        CaptureTransportTier::BrowserCdp,
        vec![
            Step::Gate(1),
            message("all good", "msg-1"),
            status(CloudActivityStatus::Completed, "st-2"),
            Step::End,
        ],
    );
    let server = RunningServer::start(driver.clone()).await;

    let mut streams = Vec::new();
    for external in ["bc-auth", "bc-drift", "bc-healthy"] {
        let attached = server.attach(external).await;
        let session = attached["sessionId"].as_str().expect("session").to_string();
        streams.push((external, server.subscribe(&session).await));
    }
    gate.send(1).expect("release");

    let completed = |values: &[Value]| {
        observations(values)
            .iter()
            .any(|(name, p)| name == "cloud.capture.status" && p["status"] == "completed")
    };
    let mut collected = HashMap::new();
    for (external, rx) in &mut streams {
        let values = collect_until(rx, completed).await;
        log.record(format_args!("{external}: {values:#?}"));
        collected.insert(*external, values);
    }

    for (external, cause) in [("bc-auth", "auth_expired"), ("bc-drift", "selector_drift")] {
        let values = &collected[external];
        let observed = observations(values);
        let degraded: Vec<_> = observed
            .iter()
            .filter(|(name, _)| name == "cloud.capture.fidelity_degraded")
            .collect();
        assert_eq!(
            degraded.len(),
            1,
            "{external}: one degraded observation: {observed:?}"
        );
        let payload = &degraded[0].1;
        assert_eq!(payload["from"], "browser_cdp", "{external}");
        assert_eq!(payload["to"], "coarse_poll", "{external}");
        assert_eq!(payload["cause"], cause, "{external}");
        // The degraded observation precedes the coarse status updates, which
        // name their tier.
        let degraded_at = observed
            .iter()
            .position(|(name, _)| name == "cloud.capture.fidelity_degraded")
            .expect("degraded");
        let coarse: Vec<_> = observed[degraded_at..]
            .iter()
            .filter(|(name, p)| {
                name == "cloud.capture.status" && p["transportTier"] == "coarse_poll"
            })
            .collect();
        // On SSE at least one coarse_poll status follows the degradation
        // (the stream can drop an event across a topic renumbering:
        // issues/2026-12-18-a-topic-follower-loses-the-event-that-carries-a-new-epoch.org);
        // the recording below must hold both, in order.
        assert!(
            !coarse.is_empty(),
            "{external}: coarse_poll status follows: {observed:?}"
        );
        let login = values.iter().filter(|v| v["type"] == "login_required").count();
        assert_eq!(
            login,
            usize::from(cause == "auth_expired"),
            "{external}: LoginRequired only on auth loss"
        );
        // Nothing was fabricated in the gap.
        assert!(
            values.iter().all(|v| v["type"] != "tool_use" && v["type"] != "file_edit"),
            "{external}: synthetic tool events: {values:?}"
        );
        // The healthy part before the failure was delivered.
        assert!(
            values.iter().any(|v| v["type"] == "log"
                && v["message"].as_str().is_some_and(|m| m.contains("working on it"))),
            "{external}: the browser_cdp message before the failure"
        );
    }

    // The recording holds the whole sequence, in order: the browser_cdp
    // message, the degraded observation, then both coarse_poll statuses.
    for (external, cause) in [("bc-auth", "auth_expired"), ("bc-drift", "selector_drift")] {
        let session = ah_rest_server::cloud_capture::session_id_for(ServiceId::Cursor, external);
        let recorded: Vec<(String, Value)> = server
            .events_ahr(&session)
            .into_iter()
            .filter_map(|event| match event {
                ah_rest_api_contract::SessionEvent::SessionActivityObservation(o) => Some((
                    String::from_utf8_lossy(&o.name).into_owned(),
                    serde_json::from_slice(&o.payload).unwrap_or(Value::Null),
                )),
                _ => None,
            })
            .collect();
        log.record(format_args!(
            "{external} recorded observations: {recorded:?}"
        ));
        let summary: Vec<(String, String, String)> = recorded
            .iter()
            .map(|(name, p)| {
                (
                    name.clone(),
                    p["transportTier"].as_str().unwrap_or_default().to_owned(),
                    p["cause"].as_str().or(p["status"].as_str()).unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let s = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        assert_eq!(
            summary,
            vec![
                s("cloud.capture.fidelity_degraded", "browser_cdp", cause),
                s("cloud.capture.status", "coarse_poll", "running"),
                s("cloud.capture.status", "coarse_poll", "completed"),
            ],
            "{external}: the recorded observations"
        );
    }

    // Negative control: a healthy browser_cdp capture reports no degradation.
    let healthy = observations(&collected["bc-healthy"]);
    assert!(
        healthy.iter().all(|(name, _)| name != "cloud.capture.fidelity_degraded"),
        "healthy: {healthy:?}"
    );
    assert!(
        healthy.iter().all(|(_, p)| p["transportTier"] == "browser_cdp"),
        "healthy stays on browser_cdp: {healthy:?}"
    );
    assert!(collected["bc-healthy"].iter().all(|v| v["type"] != "login_required"));
}
