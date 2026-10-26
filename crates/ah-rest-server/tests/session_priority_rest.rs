// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session priority over REST (`specs/Inbox-Prioritization.md`, Session
//! Priority; milestone M0 of `milestones/2026-10-14-Inbox-Prioritization`).
//!
//! The real server runs on a loopback port over the real (in-memory SQLite)
//! database through [`RestHarness`]; nothing is mocked. Each test opens an SSE
//! subscriber on the session **before** it sends the `PATCH`, then reads the
//! wire: the acceptance test waits for the `priority_changed` event, the
//! rejection twin proves its absence by pushing a sentinel event through the
//! same store and reading up to it, so neither test sleeps or races.

mod common;

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionPriority};
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// How long any one wait on the server may take before the test fails.
const WAIT: Duration = Duration::from_secs(20);

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-session-priority-{name}-{}.log",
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

/// The shared scaffolding: a real server, one session, and an SSE subscriber
/// on it that is known to be live before the test acts.
struct Fixture {
    harness: RestHarness,
    http: Client,
    session_id: String,
    sse: mpsc::UnboundedReceiver<Value>,
    log: TestLog,
}

impl Fixture {
    async fn start(name: &str) -> Self {
        let mut log = TestLog::new(name);
        let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
        let session_id = harness.create_session().await;
        log.record(format!("server {} session {session_id}", harness.rest_url));
        let http = Client::new();
        let sse = subscribe(&http, &harness.rest_url, &session_id).await;
        let mut fixture = Self {
            harness,
            http,
            session_id,
            sse,
            log,
        };
        // The server subscribes to the live broadcaster before it replays
        // history, so receiving the replayed `queued` status proves the
        // subscription that will carry the PATCH's event already exists.
        let first = fixture.next_sse().await;
        fixture.log.record(format!("first SSE event: {first}"));
        assert_eq!(first["type"], "status", "vacuity: history replay arrived");
        fixture
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.harness.rest_url)
    }

    async fn patch_priority(&mut self, level: &str) -> (StatusCode, Value) {
        let response = self
            .http
            .patch(self.url(&format!("/sessions/{}", self.session_id)))
            .json(&json!({ "priority": level }))
            .send()
            .await
            .expect("PATCH session");
        let status = response.status();
        let text = response.text().await.expect("PATCH body");
        self.log.record(format!("PATCH {level} -> {status}: {text}"));
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn get_json(&mut self, path: &str) -> Value {
        let response = self.http.get(self.url(path)).send().await.expect("GET");
        let status = response.status();
        let text = response.text().await.expect("GET body");
        self.log.record(format!("GET {path} -> {status}: {text}"));
        assert_eq!(status, StatusCode::OK, "GET {path}: {text}");
        serde_json::from_str(&text).expect("GET returns JSON")
    }

    /// The priority the detail and the list endpoints report for the session.
    async fn reported_priority(&mut self) -> (Value, Value) {
        let detail = self.get_json(&format!("/sessions/{}", self.session_id)).await;
        let list = self.get_json("/sessions").await;
        let listed = list["items"]
            .as_array()
            .expect("session list has items")
            .iter()
            .find(|item| item["id"] == self.session_id.as_str())
            .cloned()
            .expect("the session is listed");
        (detail["priority"].clone(), listed["priority"].clone())
    }

    /// The `priority_changed` events on the durable timeline.
    async fn timeline_priority_events(&self) -> Vec<SessionEvent> {
        use ah_rest_server::models::SessionStore as _;
        self.harness
            .session_store
            .get_session_events(&self.session_id)
            .await
            .expect("read the session timeline")
            .into_iter()
            .filter(|event| matches!(event, SessionEvent::PriorityChanged(_)))
            .collect()
    }

    async fn next_sse(&mut self) -> Value {
        tokio::time::timeout(WAIT, self.sse.recv())
            .await
            .expect("an SSE event within the wait")
            .expect("the SSE stream is open")
    }

    /// Read SSE events until `predicate` matches, returning everything read.
    async fn sse_until(&mut self, predicate: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let event = self.next_sse().await;
            self.log.record(format!("SSE: {event}"));
            let done = predicate(&event);
            seen.push(event);
            if done {
                return seen;
            }
        }
    }
}

/// Open `GET /sessions/{id}/events` and forward each `data:` payload.
async fn subscribe(
    http: &Client,
    rest_url: &str,
    session_id: &str,
) -> mpsc::UnboundedReceiver<Value> {
    let response = http
        .get(format!("{rest_url}/api/v1/sessions/{session_id}/events"))
        .send()
        .await
        .expect("open SSE");
    assert_eq!(response.status(), StatusCode::OK, "SSE subscription opens");
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|window| window == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..end + 2).collect();
                for line in String::from_utf8_lossy(&frame).lines() {
                    if let Some(data) = line.strip_prefix("data:") {
                        if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
                            if tx.send(value).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        }
    });
    rx
}

/// PATCH changes the priority; the timeline holds `PriorityChanged` with
/// `from`, `to` and `by`; an SSE subscriber opened before the PATCH receives
/// it; list and detail responses show the new level.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_rest_patch_session_priority_emits_event_and_sse() {
    let mut fixture = Fixture::start("accept").await;
    assert_eq!(
        fixture.reported_priority().await,
        (json!("normal"), json!("normal")),
        "a session created without a level starts at normal"
    );

    let (status, body) = fixture.patch_priority("high").await;
    assert_eq!(status, StatusCode::OK, "PATCH accepted: {body}");
    assert_eq!(
        body["priority"], "high",
        "the response is the updated session"
    );

    // Vacuity guard: the event is read off the wire, with its payload.
    let seen = fixture.sse_until(|event| event["type"] == "priority_changed").await;
    let event = seen.last().expect("an event was read");
    assert_eq!(event["from"], "normal");
    assert_eq!(event["to"], "high");
    assert!(
        event["by"].as_str().is_some_and(|by| !by.is_empty()),
        "the SSE event names who changed it: {event}"
    );

    let timeline = fixture.timeline_priority_events().await;
    assert_eq!(
        timeline.len(),
        1,
        "exactly one timeline event: {timeline:?}"
    );
    let SessionEvent::PriorityChanged(changed) = &timeline[0] else {
        unreachable!("filtered to PriorityChanged");
    };
    assert_eq!(changed.from, SessionPriority::Normal);
    assert_eq!(changed.to, SessionPriority::High);
    assert_eq!(
        String::from_utf8_lossy(&changed.by),
        event["by"].as_str().unwrap()
    );

    assert_eq!(
        fixture.reported_priority().await,
        (json!("high"), json!("high")),
        "detail and list show the new level"
    );

    // Setting the level it already has changes nothing and records nothing.
    let (status, _) = fixture.patch_priority("high").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fixture.timeline_priority_events().await.len(), 1);

    fixture.harness.shutdown();
}

/// Same scaffolding with the level "critical": 400, no timeline event, no SSE
/// event, priority unchanged.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#surfaces
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_rest_patch_session_priority_rejects_unknown_level() {
    let mut fixture = Fixture::start("reject").await;

    let (status, body) = fixture.patch_priority("critical").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unknown level refused: {body}"
    );

    // No SSE event: push a sentinel through the same store and read up to it.
    // Anything the PATCH had broadcast would arrive before the sentinel.
    use ah_rest_server::models::SessionStore as _;
    fixture
        .harness
        .session_store
        .add_session_event(
            &fixture.session_id,
            SessionEvent::log(
                SessionLogLevel::Info,
                "priority-sentinel".to_string(),
                None,
                chrono::Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .expect("push the sentinel");
    let seen = fixture.sse_until(|event| event["message"] == "priority-sentinel").await;
    assert!(
        seen.iter().all(|event| event["type"] != "priority_changed"),
        "no priority_changed event was broadcast: {seen:?}"
    );

    assert!(
        fixture.timeline_priority_events().await.is_empty(),
        "no timeline event was recorded"
    );
    assert_eq!(
        fixture.reported_priority().await,
        (json!("normal"), json!("normal")),
        "the priority is unchanged"
    );

    fixture.harness.shutdown();
}
