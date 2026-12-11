// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Rings on the hub (VCP-M1a, `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org`):
//! the call requests and urgent calls that ring every surface of the user,
//! and the first response that ends the ring everywhere
//! (`specs/REST-Service/API.md` § Voice Input, TTS, and Calls;
//! `specs/WebUI-PRD.md` WCALL-AREQ2).
//!
//! - **The first response wins.** Two surfaces answer one ring at once:
//!   exactly one gets the call, the other gets `409` naming the winner.
//! - **The ring ends everywhere within 1 s.** Three subscribers of
//!   `GET /voice/rings/events` see `ring_ended` within 1 s of the answer, on
//!   each of 50 rings.
//! - **A (re)connection starts with what still rings.** A subscriber that
//!   connects while a call rings receives it first; one that connects after
//!   the ring ended does not.
//! - **An unanswered ring ends by itself** at `ring_timeout_s`, as
//!   `unanswered`, and a late answer gets `409`.
//! - **Malformed responses are refused**: `text_me` on a call request, an
//!   unknown response, an unknown ring, a response without a surface.
//!
//! # Mocks
//!
//! None: a real server over real HTTP on a real SQLite database, with the
//! real clock. The ring timeout is set to 2 s through `ServerConfig` so the
//! timeout test takes seconds, not the default 45.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode, VoiceCallServerConfig};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-voice-rings");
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

/// One SSE frame: its `event` and its `data` as JSON.
#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

/// The frames of an open `text/event-stream` response, in order.
struct Frames {
    response: reqwest::Response,
    buffer: String,
}

impl Frames {
    fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            buffer: String::new(),
        }
    }

    /// The next frame with an `event` (keep-alive comments are skipped),
    /// within `limit`, or `None` when none arrives in time.
    async fn try_next(&mut self, limit: Duration) -> Option<Frame> {
        tokio::time::timeout(limit, async {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let block = self.buffer[..end].to_string();
                    self.buffer.drain(..end + 2);
                    let mut event = String::new();
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(value) = line.strip_prefix("event:") {
                            event = value.trim().to_string();
                        } else if let Some(value) = line.strip_prefix("data:") {
                            data.push_str(value.trim());
                        }
                    }
                    if event.is_empty() {
                        continue;
                    }
                    let data = serde_json::from_str(&data).expect("a JSON frame");
                    return Frame { event, data };
                }
                let chunk =
                    self.response.chunk().await.expect("bytes").expect("the stream stays open");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            }
        })
        .await
        .ok()
    }

    async fn next(&mut self, limit: Duration) -> Frame {
        self.try_next(limit).await.expect("a frame in time")
    }
}

struct Hub {
    harness: RestHarness,
    client: reqwest::Client,
}

impl Hub {
    async fn start(ring_timeout: Duration) -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            voice_call: VoiceCallServerConfig::with_ring_timeout(ring_timeout),
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        Self {
            harness,
            client: reqwest::Client::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.harness.rest_url)
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self.client.post(self.url(path)).json(&body).send().await.expect("post");
        let status = response.status();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        (status, body)
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let response = self.client.get(self.url(path)).send().await.expect("get");
        let status = response.status();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        (status, body)
    }

    async fn subscribe(&self) -> Frames {
        let response =
            self.client.get(self.url("/voice/rings/events")).send().await.expect("stream");
        assert_eq!(response.status(), StatusCode::OK, "the ring stream opens");
        assert!(
            response.headers()["content-type"]
                .to_str()
                .expect("content type")
                .starts_with("text/event-stream"),
            "the ring stream is SSE"
        );
        Frames::new(response)
    }

    /// Publishes a call request and returns its id, which is its ring's id.
    async fn call_request(&self, title: &str) -> String {
        let (status, body) = self
            .post(
                "/manager/call-requests",
                json!({
                    "title": title,
                    "situation": "The landing of fes-m13 failed twice on the same test.",
                    "whoAsks": "the Manager",
                    "questions": ["Retry it, or hold the branch?"],
                    "brief": "# Brief\n\nThe landing failed twice.",
                }),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "a call request is published: {body}"
        );
        body["requestId"].as_str().expect("a request id").to_string()
    }

    /// Places an urgent call and returns its id, which is its ring's id.
    async fn urgent_call(&self, title: &str) -> String {
        let (status, body) = self
            .post(
                "/manager/urgent-calls",
                json!({
                    "title": title,
                    "reason": "irreversible_soon",
                    "urgency": "critical",
                    "whyNow": "A force-push to dev starts in ten minutes.",
                    "situation": "A session is about to force-push dev.",
                    "questions": ["Stop it?"],
                    "brief": "# Brief\n\nA force-push is scheduled.",
                }),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "an urgent call is placed: {body}"
        );
        body["callId"].as_str().expect("an urgent call id").to_string()
    }
}

fn surface(id: &str, label: &str) -> Value {
    json!({ "id": id, "label": label })
}

#[tokio::test]
async fn the_first_response_wins_and_a_later_one_is_told_who_answered() {
    let mut log = TestLog::new("first_response_wins");
    let hub = Hub::start(Duration::from_secs(45)).await;

    // A call request, accepted from two surfaces at once.
    let request = hub.call_request("The fes-m13 landing").await;
    let hub_ref = &hub;
    let accept = |id: &'static str, label: &'static str| {
        let path = format!("/manager/call-requests/{request}/accept");
        let body = json!({ "surface": surface(id, label) });
        async move { hub_ref.post(&path, body).await }
    };
    let (a, b) = tokio::join!(
        accept("tab-a", "Firefox on Linux"),
        accept("tab-b", "Agent Harbor app on m1-mini")
    );
    log.line(format!("accept a: {a:?}; accept b: {b:?}"));
    let a_body = a.1.clone();
    let (won, lost) = match (a.0, b.0) {
        (StatusCode::OK, StatusCode::CONFLICT) => (a, b),
        (StatusCode::CONFLICT, StatusCode::OK) => (b, a),
        other => panic!("exactly one accept wins: {other:?}"),
    };
    assert!(
        won.1["callId"].as_str().is_some_and(|id| !id.is_empty()),
        "the winner gets the call: {}",
        won.1
    );
    assert_eq!(
        lost.1["outcome"], "answered",
        "the loser is told it was answered"
    );
    let winner_label = if won.1 == a_body {
        "Firefox on Linux"
    } else {
        "Agent Harbor app on m1-mini"
    };
    assert_eq!(
        lost.1["by"]["label"], winner_label,
        "the loser is told where: {}",
        lost.1
    );

    // A decline after the answer loses too.
    let (status, body) = hub
        .post(
            &format!("/manager/call-requests/{request}/decline"),
            json!({ "surface": surface("tab-c", "Chrome on macOS") }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a decline after the answer is refused: {body}"
    );

    // An urgent call: an answer and a decline race; one wins.
    let urgent = hub.urgent_call("A force-push to dev").await;
    let respond = |response: &'static str, id: &'static str| {
        let path = format!("/manager/urgent-calls/{urgent}/respond");
        let body = json!({ "response": response, "surface": surface(id, id) });
        async move { hub_ref.post(&path, body).await }
    };
    let (answer, decline) = tokio::join!(respond("answer", "phone"), respond("decline", "desk"));
    log.line(format!("answer: {answer:?}; decline: {decline:?}"));
    let statuses = [answer.0, decline.0];
    assert_eq!(
        statuses.iter().filter(|status| **status == StatusCode::OK).count(),
        1,
        "exactly one response wins: {statuses:?}"
    );
    if answer.0 == StatusCode::OK {
        assert!(
            answer.1["callId"].as_str().is_some(),
            "an answer opens a call"
        );
        assert_eq!(decline.1["outcome"], "answered");
    } else {
        assert_eq!(decline.1["outcome"], "declined");
        assert!(
            decline.1.get("callId").is_none_or(Value::is_null),
            "a decline opens no call"
        );
        assert_eq!(answer.1["outcome"], "declined");
        assert_eq!(answer.1["by"]["id"], "desk");
    }
}

#[tokio::test]
async fn a_ring_ends_on_every_subscriber_within_a_second_of_its_answer() {
    let mut log = TestLog::new("retracts_within_1s");
    let hub = Hub::start(Duration::from_secs(45)).await;
    let mut subscribers = vec![
        hub.subscribe().await,
        hub.subscribe().await,
        hub.subscribe().await,
    ];

    let mut worst = Duration::ZERO;
    for round in 0..50 {
        let request = hub.call_request(&format!("Round {round}")).await;
        for frames in &mut subscribers {
            let frame = frames.next(Duration::from_secs(5)).await;
            assert_eq!(frame.event, "ring_started", "round {round}: {frame:?}");
            assert_eq!(frame.data["ring"]["ringId"], request.as_str());
        }
        let answered = Instant::now();
        let (status, body) = hub
            .post(
                &format!("/manager/call-requests/{request}/accept"),
                json!({ "surface": surface("tab-a", "Firefox on Linux") }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "round {round}: {body}");
        for (index, frames) in subscribers.iter_mut().enumerate() {
            let frame = frames.next(Duration::from_secs(5)).await;
            let elapsed = answered.elapsed();
            worst = worst.max(elapsed);
            assert_eq!(
                frame.event, "ring_ended",
                "round {round}, subscriber {index}: {frame:?}"
            );
            assert_eq!(frame.data["ringId"], request.as_str());
            assert_eq!(frame.data["outcome"], "answered");
            assert_eq!(frame.data["by"]["label"], "Firefox on Linux");
        }
    }
    log.line(format!("worst ring_ended after the answer: {worst:?}"));
    assert!(
        worst < Duration::from_secs(1),
        "every ring ended within 1 s: worst {worst:?}"
    );
}

#[tokio::test]
async fn a_new_subscriber_gets_what_still_rings_and_nothing_that_ended() {
    let mut log = TestLog::new("snapshot_on_connect");
    let hub = Hub::start(Duration::from_secs(45)).await;

    let ringing = hub.urgent_call("Still ringing").await;
    let ended = hub.call_request("Already declined").await;
    let (status, body) = hub
        .post(
            &format!("/manager/call-requests/{ended}/decline"),
            json!({ "surface": surface("tab-a", "Firefox on Linux"), "later": null }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "declined");

    let (status, list) = hub.get("/voice/rings").await;
    log.line(format!("GET /voice/rings: {status} {list}"));
    assert_eq!(status, StatusCode::OK);
    let rings = list["rings"].as_array().expect("rings");
    assert_eq!(rings.len(), 1, "only the ringing call is listed: {list}");
    let ring = &rings[0];
    assert_eq!(ring["ringId"], ringing.as_str());
    assert_eq!(ring["kind"], "urgent_call");
    assert_eq!(ring["title"], "Still ringing");
    assert_eq!(ring["reason"], "irreversible_soon");
    assert_eq!(ring["whyNow"], "A force-push to dev starts in ten minutes.");
    assert_eq!(ring["firstQuestion"], "Stop it?");
    assert_eq!(
        ring["engineReady"], false,
        "no call engine is configured here"
    );
    assert_eq!(ring["openingReady"], false, "nor a prepared opening");
    assert!(ring["ringEndsAt"].as_str().is_some(), "{ring}");

    // A connection made now starts with the ringing call, and only with it.
    let mut frames = hub.subscribe().await;
    let first = frames.next(Duration::from_secs(5)).await;
    assert_eq!(first.event, "ring_started");
    assert_eq!(first.data["ring"]["ringId"], ringing.as_str());
    assert!(
        frames.try_next(Duration::from_millis(500)).await.is_none(),
        "the declined ring is not replayed"
    );

    // After it ends, a new connection starts with nothing.
    let (status, _) = hub
        .post(
            &format!("/manager/urgent-calls/{ringing}/respond"),
            json!({ "response": "later", "laterUntil": "2026-11-27T18:00:00Z", "surface": surface("desk", "Desk") }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let mut late = hub.subscribe().await;
    assert!(
        late.try_next(Duration::from_millis(500)).await.is_none(),
        "nothing rings, so nothing is sent"
    );
    let next = hub.call_request("A new one").await;
    let frame = late.next(Duration::from_secs(5)).await;
    assert_eq!(frame.event, "ring_started");
    assert_eq!(frame.data["ring"]["ringId"], next.as_str());
}

#[tokio::test]
async fn an_unanswered_ring_ends_by_itself_at_the_ring_timeout() {
    let mut log = TestLog::new("times_out");
    let timeout = Duration::from_secs(2);
    let hub = Hub::start(timeout).await;
    let mut frames = hub.subscribe().await;

    let placed = Instant::now();
    let urgent = hub.urgent_call("Nobody answers").await;
    let started = frames.next(Duration::from_secs(5)).await;
    assert_eq!(started.event, "ring_started");
    let ended = frames.next(timeout + Duration::from_secs(3)).await;
    let elapsed = placed.elapsed();
    log.line(format!("ring_ended after {elapsed:?}: {ended:?}"));
    assert_eq!(ended.event, "ring_ended");
    assert_eq!(ended.data["ringId"], urgent.as_str());
    assert_eq!(ended.data["outcome"], "unanswered");
    assert!(
        ended.data.get("by").is_none_or(Value::is_null),
        "no surface ended it"
    );
    assert!(
        elapsed >= timeout - Duration::from_secs(1) && elapsed <= timeout + Duration::from_secs(1),
        "the ring ends at ring_timeout_s ± 1 s: {elapsed:?}"
    );

    let (_, list) = hub.get("/voice/rings").await;
    assert_eq!(list["rings"].as_array().map(Vec::len), Some(0), "{list}");
    let (status, body) = hub
        .post(
            &format!("/manager/urgent-calls/{urgent}/respond"),
            json!({ "response": "answer", "surface": surface("phone", "Phone") }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a late answer is refused: {body}"
    );
    assert_eq!(body["outcome"], "unanswered");
}

#[tokio::test]
async fn malformed_responses_are_refused_and_change_nothing() {
    let hub = Hub::start(Duration::from_secs(45)).await;
    let request = hub.call_request("A call request").await;
    let urgent = hub.urgent_call("An urgent call").await;

    let cases = [
        (
            format!("/manager/urgent-calls/{request}/respond"),
            json!({ "response": "text_me", "surface": surface("a", "A") }),
            StatusCode::NOT_FOUND,
            "a call request is not an urgent call",
        ),
        (
            format!("/manager/urgent-calls/{urgent}/respond"),
            json!({ "response": "shout", "surface": surface("a", "A") }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "an unknown response",
        ),
        (
            format!("/manager/urgent-calls/{urgent}/respond"),
            json!({ "response": "answer" }),
            StatusCode::UNPROCESSABLE_ENTITY,
            "a response that names no surface",
        ),
        (
            format!("/manager/call-requests/{urgent}/accept"),
            json!({ "surface": surface("a", "A") }),
            StatusCode::NOT_FOUND,
            "an urgent call is not a call request",
        ),
        (
            "/manager/call-requests/no-such-ring/accept".to_string(),
            json!({ "surface": surface("a", "A") }),
            StatusCode::NOT_FOUND,
            "an unknown ring",
        ),
    ];
    for (path, body, expected, what) in cases {
        let (status, response) = hub.post(&path, body).await;
        assert_eq!(status, expected, "{what}: {response}");
    }
    let (_, list) = hub.get("/voice/rings").await;
    assert_eq!(
        list["rings"].as_array().map(Vec::len),
        Some(2),
        "both still ring: {list}"
    );

    for (path, body, what) in [
        (
            "/manager/call-requests",
            json!({ "situation": "no title" }),
            "a call request without a title",
        ),
        (
            "/manager/urgent-calls",
            json!({ "title": "t", "reason": "bored", "urgency": "critical", "whyNow": "w", "situation": "s" }),
            "an urgent call with a reason off the closed list",
        ),
        (
            "/manager/urgent-calls",
            json!({ "title": "t", "reason": "fleet_blocked", "urgency": "low", "whyNow": "w", "situation": "s" }),
            "an urgent call below High",
        ),
        (
            "/manager/urgent-calls",
            json!({ "title": "t", "reason": "fleet_blocked", "urgency": "high", "situation": "s" }),
            "an urgent call without its Why now",
        ),
    ] {
        let (status, response) = hub.post(path, body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{what}: {response}"
        );
    }
}

/// A notification's action (VCP-M5's PWA) answers through the service
/// worker's same-origin `fetch`: the WebUI's session cookie, with the
/// `Sec-Fetch-Site: same-origin` a browser sends on it
/// (https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header), and no
/// page. API.md: "The response routes of call requests and urgent calls
/// accept the user's session cookie from a service worker's same-origin
/// `fetch`".
///
/// The hub here requires a credential (an API key is configured), so the
/// two negative controls mean something: a decline with no credential is
/// refused, and the cookie on a cross-site post is refused, and the call
/// still rings after both.
#[tokio::test]
async fn vcp_1a_a_notification_action_responds_with_the_webui_cookie() {
    use ah_rest_server::data_auth::{UI_SESSION_COOKIE, UiCredentialKind};
    const KEY: &str = "vcp-1a-service-worker-key";
    let mut log = TestLog::new("service_worker_cookie");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        deployment_mode: DeploymentMode::SingleUser,
        api_key: Some(KEY.to_string()),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        voice_call: VoiceCallServerConfig::with_ring_timeout(Duration::from_secs(45)),
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let url = |path: &str| format!("{}/api/v1{path}", harness.rest_url);
    let client = reqwest::Client::new();

    let created = client
        .post(url("/manager/call-requests"))
        .header("authorization", format!("ApiKey {KEY}"))
        .json(&json!({ "title": "Decline from a notification", "situation": "s" }))
        .send()
        .await
        .expect("publish");
    assert_eq!(created.status(), StatusCode::CREATED);
    let ring = created.json::<Value>().await.expect("json")["requestId"]
        .as_str()
        .expect("request id")
        .to_string();
    let still_rings = || async {
        let rings = client
            .get(url("/voice/rings"))
            .header("authorization", format!("ApiKey {KEY}"))
            .send()
            .await
            .expect("rings")
            .json::<Value>()
            .await
            .expect("json");
        rings["rings"]
            .as_array()
            .is_some_and(|rings| rings.iter().any(|r| r["ringId"] == ring.as_str()))
    };

    let code = harness.ui_auth.mint(UiCredentialKind::LoginCode).expect("a login code");
    let secret = harness
        .ui_auth
        .exchange_login_code(&code)
        .await
        .expect("the exchange")
        .expect("a live code")
        .0;
    let cookie = format!("{UI_SESSION_COOKIE}={secret}");
    let decline = || {
        client
            .post(url(&format!("/manager/call-requests/{ring}/decline")))
            .json(&json!({ "surface": { "id": "phone-sw", "label": "Phone" } }))
    };

    let anonymous = decline().send().await.expect("no credential");
    log.line(format!("anonymous: {}", anonymous.status()));
    assert!(
        anonymous.status().is_client_error(),
        "no credential is refused: {}",
        anonymous.status()
    );

    let cross_site = decline()
        .header("cookie", &cookie)
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .expect("a cross-site post");
    log.line(format!("cross-site: {}", cross_site.status()));
    assert!(
        cross_site.status().is_client_error(),
        "the cookie on a cross-site post is refused: {}",
        cross_site.status()
    );
    assert!(still_rings().await, "the call still rings");

    let accepted = decline()
        .header("cookie", &cookie)
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .expect("the service worker's fetch");
    let status = accepted.status();
    let body = accepted.text().await.unwrap_or_default();
    log.line(format!("same-origin: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!still_rings().await, "the decline ended the ring");
}
