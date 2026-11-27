// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FES-M1 (`milestones/2026-11-03-Front-End-Surfaces.milestones.org`): the
//! mock server plays a fleet scenario (`specs/Scenario-Format.md` § Fleet
//! scenarios) onto `GET /api/v1/session-lifecycle/events` and
//! `GET /api/v1/sessions`, and reports the fleet clock on
//! `GET /__mock__/state`, so a front-end's tests watch a fleet without a
//! real server.

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::OriginFrontEnd;
use ah_rest_api_contract::{SessionLifecycleEvent, SessionLifecycleKind, SessionLifecycleResync};
use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions};
use ah_rest_server::{Server, ServerConfig};
use futures::StreamExt;

const FEED: &str = "/api/v1/session-lifecycle/events";
/// The fleet runs 20 times faster than written: its 9 s take 450 ms.
const SPEED: f64 = 0.05;

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-mock-fleet-scenario");
        std::fs::create_dir_all(&dir).expect("log dir");
        Self {
            path: dir.join(format!("{test}-{}.log", uuid::Uuid::new_v4().simple())),
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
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

fn fleet_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/fleet")
        .join(format!("{name}.yaml"))
}

/// The mock server, playing `scenario`, at its base URL.
async fn mock_server(scenario: PathBuf) -> (String, tokio::task::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let playback = ScenarioPlaybackOptions {
        speed_multiplier: SPEED,
        ..ScenarioPlaybackOptions::with_files(vec![scenario])
    };
    let deps = MockServerDependencies::with_options(config.clone(), playback)
        .await
        .expect("mock dependencies");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let handle = tokio::spawn(async move {
        let _ = server.run().await;
    });
    let base = format!("http://{addr}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while reqwest::get(format!("{base}/api/v1/healthz"))
        .await
        .map_or(true, |response| !response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the mock did not come up"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (base, handle)
}

async fn next_event(stream: &mut EventStream) -> SseEvent {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stream.next().await {
                Some(Ok(SseItem::Event(event))) => return event,
                Some(Ok(SseItem::Comment(_))) => {}
                other => panic!("the feed ended: {other:?}"),
            }
        }
    })
    .await
    .expect("a feed frame within 10 s")
}

/// The feed from the journal's first change: the epoch comes from the
/// `resync` a cursor-less subscription starts with, and `after=<epoch>-0`
/// replays every change since playback began (the fleet starts before the
/// server listens), then streams live.
async fn feed_from_the_start(base: &str) -> EventStream {
    let api = RestClient::from_url(base, AuthConfig::default()).expect("client");
    let mut probe = api.open_event_stream(FEED).await.expect("open the feed");
    let first = next_event(&mut probe).await;
    assert_eq!(first.event.as_deref(), Some("resync"), "{first:?}");
    let resync: SessionLifecycleResync = serde_json::from_str(&first.data).expect("resync");
    drop(probe);
    let epoch = resync.cursor.split('-').next().expect("epoch").to_string();
    api.open_event_stream(&format!("{FEED}?after={epoch}-0"))
        .await
        .expect("open the feed from the start")
}

/// The mock server, given a fleet scenario, emits `session_created` for each
/// session on the lifecycle feed in timeline order, each with its front-end;
/// plays the fleet events (the WebUI session completes, the direct ah-lite
/// session is removed); lists the sessions in `GET /api/v1/sessions` with
/// their front-ends; and reports the fleet clock on `GET /__mock__/state`.
///
/// Vacuity guard: asserts the exact number and order of `session_created`
/// events.
///
/// @tag front-end-surfaces
/// @spec specs/Scenario-Format.md#fleet-scenarios-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn test_mock_server_plays_fleet_scenario_onto_lifecycle_feed() {
    let mut log = TestLog::new("plays_fleet");
    let (base, server) = mock_server(fleet_file("three_front_ends_one_waits")).await;
    let mut feed = feed_from_the_start(&base).await;

    let mut created: Vec<(String, OriginFrontEnd)> = Vec::new();
    let mut completed = None;
    let mut removed = None;
    while removed.is_none() {
        let event = next_event(&mut feed).await;
        log.record(format!("{:?}: {}", event.event, event.data));
        if event.event.as_deref() != Some("lifecycle") {
            continue;
        }
        let frame: SessionLifecycleEvent = serde_json::from_str(&event.data).expect("frame");
        match frame.kind {
            SessionLifecycleKind::SessionCreated => {
                created.push((frame.session_id, frame.origin_front_end));
            }
            SessionLifecycleKind::SessionCompleted if frame.session_id == "s-webui" => {
                completed = Some(frame);
            }
            SessionLifecycleKind::SessionRemoved => removed = Some(frame),
            _ => {}
        }
    }
    assert_eq!(
        created,
        vec![
            ("s-webui".to_string(), OriginFrontEnd::WebUi),
            ("s-lite".to_string(), OriginFrontEnd::AhLite),
            ("s-tui".to_string(), OriginFrontEnd::Tui),
            ("s-manager".to_string(), OriginFrontEnd::Manager),
        ],
        "session_created in timeline order, each once"
    );
    assert!(
        completed.is_some(),
        "the WebUI session's completion was not published"
    );
    let removed = removed.expect("removed");
    assert_eq!(removed.session_id, "s-lite");
    assert_eq!(removed.origin_front_end, OriginFrontEnd::AhLite);

    let list: serde_json::Value = reqwest::get(format!("{base}/api/v1/sessions"))
        .await
        .expect("list")
        .json()
        .await
        .expect("json");
    let mut listed: Vec<(String, String)> = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["id"].as_str().expect("id").to_string(),
                item["originFrontEnd"].as_str().expect("originFrontEnd").to_string(),
            )
        })
        .collect();
    listed.sort();
    log.record(format!("listed: {listed:?}"));
    assert_eq!(
        listed,
        vec![
            ("s-manager".to_string(), "manager".to_string()),
            ("s-tui".to_string(), "tui".to_string()),
            ("s-webui".to_string(), "webui".to_string()),
        ]
    );

    let state: serde_json::Value = reqwest::get(format!("{base}/__mock__/state"))
        .await
        .expect("state")
        .json()
        .await
        .expect("state json");
    log.record(format!("state: {state}"));
    assert_eq!(state["fleet"]["name"], "three_front_ends_one_waits");
    assert!(
        state["fleet"]["clockMs"].as_u64().expect("clockMs") >= 9000,
        "the fleet clock is behind its last event: {state}"
    );
    server.abort();
}
