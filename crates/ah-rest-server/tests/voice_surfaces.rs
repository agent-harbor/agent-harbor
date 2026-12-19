// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Surfaces and their capabilities on the hub (VCP-M1i,
//! `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org`;
//! `specs/Voice-Channel.md` § Surface capabilities; `specs/REST-Service/API.md`
//! `PUT`/`GET /api/v1/voice/surfaces`):
//!
//! - **A surface is declared and listed.** `PUT /voice/surfaces/{surfaceId}`
//!   declares one, with its label and capabilities; `GET /voice/surfaces`
//!   lists the user's, each with when it was last seen.
//! - **Every response declares its surface.** Answering or declining a ring
//!   records the surface it names, capabilities and all.
//! - **The latest declaration counts, field by field.** A declaration that
//!   leaves a capability out keeps the one declared before; a new value
//!   replaces it.
//! - **Subscribing names the surface.** `GET /voice/rings/events?surface=<id>`
//!   refreshes that surface's last-seen time.
//! - **A surface is online while a page subscribes as it.** The listing's
//!   `online` is true while a ring stream named for the surface is open, and
//!   false once the last one closes.
//! - **A malformed declaration is refused** (`422`): a kind, screen or input
//!   outside the spec's lists, an empty label, a body naming another id.
//!
//! # Mocks
//!
//! None: a real server over real HTTP on a real SQLite database, with the
//! real clock.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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
        let dir = std::env::temp_dir().join("ah-rest-server-voice-surfaces");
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

struct Hub {
    harness: RestHarness,
    client: reqwest::Client,
}

impl Hub {
    async fn start() -> Self {
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            voice_call: VoiceCallServerConfig::with_ring_timeout(Duration::from_secs(45)),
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

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        log: &mut TestLog,
        what: &str,
    ) -> (StatusCode, Value) {
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        log.line(format!("{what}: {status} {text}"));
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn put(&self, path: &str, body: Value, log: &mut TestLog) -> (StatusCode, Value) {
        self.send(
            self.client.put(self.url(path)).json(&body),
            log,
            &format!("PUT {path}"),
        )
        .await
    }

    async fn post(&self, path: &str, body: Value, log: &mut TestLog) -> (StatusCode, Value) {
        self.send(
            self.client.post(self.url(path)).json(&body),
            log,
            &format!("POST {path}"),
        )
        .await
    }

    async fn surfaces(&self, log: &mut TestLog) -> Vec<Value> {
        let (status, body) = self
            .send(
                self.client.get(self.url("/voice/surfaces")),
                log,
                "GET /voice/surfaces",
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["surfaces"].as_array().expect("surfaces").clone()
    }

    async fn surface(&self, id: &str, log: &mut TestLog) -> Value {
        self.surfaces(log)
            .await
            .into_iter()
            .find(|surface| surface["id"] == id)
            .unwrap_or_else(|| panic!("surface {id} is listed"))
    }

    async fn urgent_call(&self, log: &mut TestLog) -> String {
        let (status, body) = self
            .post(
                "/manager/urgent-calls",
                json!({
                    "title": "A force-push to dev",
                    "reason": "irreversible_soon",
                    "urgency": "critical",
                    "whyNow": "It starts in ten minutes.",
                    "situation": "A session is about to force-push dev.",
                    "questions": ["Stop it?"],
                }),
                log,
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["callId"].as_str().expect("ring id").to_string()
    }
}

fn living_room_tv() -> Value {
    json!({
        "label": "Living room TV",
        "kind": "browser",
        "mic": false,
        "speaker": true,
        "screen": "large",
        "inputs": ["dpad", "pointer"],
        "shared": true,
    })
}

#[tokio::test]
async fn vcp_1i_a_surface_is_declared_and_listed() {
    let mut log = TestLog::new("declared_and_listed");
    let hub = Hub::start().await;
    assert!(
        hub.surfaces(&mut log).await.is_empty(),
        "no surface before one is declared"
    );
    let (status, body) = hub.put("/voice/surfaces/tv-1", living_room_tv(), &mut log).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let surface = hub.surface("tv-1", &mut log).await;
    for (field, value) in living_room_tv().as_object().expect("object") {
        assert_eq!(&surface[field], value, "{field} is listed as declared");
    }
    assert!(
        surface["lastSeenAt"]
            .as_str()
            .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok()),
        "the surface says when it was last seen: {surface}"
    );
}

#[tokio::test]
async fn vcp_1i_a_response_declares_its_surface() {
    let mut log = TestLog::new("response_declares");
    let hub = Hub::start().await;
    let ring = hub.urgent_call(&mut log).await;
    let (status, body) = hub
        .post(
            &format!("/manager/urgent-calls/{ring}/respond"),
            json!({
                "response": "decline",
                "surface": {
                    "id": "phone-1", "label": "Phone", "kind": "pwa", "mic": true, "speaker": true,
                    "screen": "small", "inputs": ["touch"], "shared": false
                },
            }),
            &mut log,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let surface = hub.surface("phone-1", &mut log).await;
    assert_eq!(surface["label"], "Phone");
    assert_eq!(surface["kind"], "pwa");
    assert_eq!(surface["screen"], "small");
    assert_eq!(surface["inputs"], json!(["touch"]));
    assert_eq!(surface["mic"], true);
}

#[tokio::test]
async fn vcp_1i_the_latest_declaration_counts_field_by_field() {
    let mut log = TestLog::new("field_by_field");
    let hub = Hub::start().await;
    let (status, _) = hub.put("/voice/surfaces/tv-1", living_room_tv(), &mut log).await;
    assert_eq!(status, StatusCode::OK);
    // A response that names the surface with its label only keeps its capabilities.
    let ring = hub.urgent_call(&mut log).await;
    let (status, body) = hub
        .post(
            &format!("/manager/urgent-calls/{ring}/respond"),
            json!({ "response": "decline", "surface": { "id": "tv-1", "label": "TV" } }),
            &mut log,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let surface = hub.surface("tv-1", &mut log).await;
    assert_eq!(surface["label"], "TV", "the label is the latest");
    assert_eq!(surface["screen"], "large", "a capability left out is kept");
    assert_eq!(surface["shared"], true);
    // A new value replaces the old one.
    let (status, _) = hub
        .put(
            "/voice/surfaces/tv-1",
            json!({ "label": "TV", "screen": "none" }),
            &mut log,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hub.surface("tv-1", &mut log).await["screen"], "none");
    assert_eq!(
        hub.surfaces(&mut log).await.len(),
        1,
        "one surface, however often it is declared"
    );
}

#[tokio::test]
async fn vcp_1i_subscribing_refreshes_when_the_surface_was_last_seen() {
    let mut log = TestLog::new("subscribing_refreshes");
    let hub = Hub::start().await;
    let (status, _) = hub.put("/voice/surfaces/tv-1", living_room_tv(), &mut log).await;
    assert_eq!(status, StatusCode::OK);
    let before = hub.surface("tv-1", &mut log).await["lastSeenAt"]
        .as_str()
        .expect("seen")
        .to_string();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let stream = hub
        .client
        .get(hub.url("/voice/rings/events?surface=tv-1"))
        .send()
        .await
        .expect("stream");
    assert_eq!(
        stream.status(),
        StatusCode::OK,
        "the ring stream opens with a surface named"
    );
    let after = hub.surface("tv-1", &mut log).await["lastSeenAt"]
        .as_str()
        .expect("seen")
        .to_string();
    let parse = |at: &str| chrono::DateTime::parse_from_rfc3339(at).expect("time");
    assert!(
        parse(&after) > parse(&before),
        "subscribing refreshed it: {before} -> {after}"
    );
    drop(stream);
}

/// Polls the listing until surface `id`'s `online` is `expected`, and says
/// whether it got there. A closed connection reaches the hub when the server
/// next reads or writes it; 20 s covers the stream's 15 s keep-alive, the
/// latest it writes.
async fn wait_online(hub: &Hub, id: &str, expected: bool, log: &mut TestLog) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if hub.surface(id, log).await["online"] == expected {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn vcp_m1k_a_surface_is_online_while_a_page_subscribes_as_it() {
    let mut log = TestLog::new("online");
    let hub = Hub::start().await;
    for id in ["tv-1", "desk-1"] {
        let (status, body) =
            hub.put(&format!("/voice/surfaces/{id}"), living_room_tv(), &mut log).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(
        hub.surface("tv-1", &mut log).await["online"],
        false,
        "no page is subscribed as it yet"
    );
    let subscribe =
        |id: &str| hub.client.get(hub.url(&format!("/voice/rings/events?surface={id}"))).send();
    let first = subscribe("tv-1").await.expect("stream");
    assert_eq!(first.status(), StatusCode::OK);
    assert!(
        wait_online(&hub, "tv-1", true, &mut log).await,
        "a page is subscribed as tv-1"
    );
    assert_eq!(
        hub.surface("desk-1", &mut log).await["online"],
        false,
        "only the surface subscribed as is online"
    );
    let second = subscribe("tv-1").await.expect("stream");
    assert_eq!(second.status(), StatusCode::OK);
    drop(first);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        hub.surface("tv-1", &mut log).await["online"],
        true,
        "a second page is still subscribed"
    );
    drop(second);
    assert!(
        wait_online(&hub, "tv-1", false, &mut log).await,
        "the last page closed"
    );
}

#[tokio::test]
async fn vcp_1i_a_malformed_declaration_is_refused() {
    let mut log = TestLog::new("malformed");
    let hub = Hub::start().await;
    for (what, body) in [
        (
            "a kind outside the list",
            json!({ "label": "x", "kind": "toaster" }),
        ),
        (
            "a screen outside the list",
            json!({ "label": "x", "screen": "huge" }),
        ),
        (
            "an input outside the list",
            json!({ "label": "x", "inputs": ["nose"] }),
        ),
        ("an empty label", json!({ "label": " " })),
        (
            "another id in the body",
            json!({ "id": "tv-2", "label": "x" }),
        ),
    ] {
        let (status, body) = hub.put("/voice/surfaces/tv-1", body, &mut log).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{what} is refused: {body}"
        );
    }
    assert!(
        hub.surfaces(&mut log).await.is_empty(),
        "nothing refused is kept"
    );
}
