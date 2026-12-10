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

/// The mock server, playing `scenario` at [`SPEED`], at its base URL.
async fn mock_server(scenario: PathBuf) -> (String, tokio::task::JoinHandle<()>) {
    mock_server_at(scenario, SPEED).await
}

/// The mock server, playing `scenario` at `speed`, at its base URL.
async fn mock_server_at(scenario: PathBuf, speed: f64) -> (String, tokio::task::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let playback = ScenarioPlaybackOptions {
        speed_multiplier: speed,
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

/// The sessions `GET /api/v1/inbox` lists an item for, with the item's id,
/// sorted by session.
async fn inbox_items(base: &str) -> Vec<(String, String)> {
    let inbox: serde_json::Value = reqwest::get(format!("{base}/api/v1/inbox"))
        .await
        .expect("inbox")
        .json()
        .await
        .expect("inbox json");
    let mut items: Vec<(String, String)> = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["session"]["id"].as_str().expect("session id").to_string(),
                item["id"].as_str().expect("item id").to_string(),
            )
        })
        .collect();
    items.sort();
    items
}

/// Issue `issues/2026-11-28-a-fleet-scenarios-inboxitemanswered-leaves-the-question-waiting-in-the-mocks-inbox.org`:
/// a fleet scenario's `inboxItemAnswered` answers the question its
/// `inboxItem` asked, as a person's answer does. The item leaves
/// `GET /api/v1/inbox`, and `GET /api/v1/inbox/events` names it as `left`.
/// Before the fix the answer only set the session `running`, and a question
/// outlives its agent's run, so the item stayed listed.
///
/// Vacuity guard: both questions are listed before the answer (played at
/// 4 s, in real time). Control: the other session's question, which nobody
/// answers, is still listed after it.
///
/// @tag front-end-surfaces
/// @spec specs/Scenario-Format.md#fleet-scenarios-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn test_an_answered_fleet_question_leaves_the_mocks_inbox() {
    let mut log = TestLog::new("answered_leaves");
    let (base, server) = mock_server_at(fleet_file("two_questions_one_answered"), 1.0).await;
    let api = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let mut changes = api.open_event_stream("/api/v1/inbox/events").await.expect("inbox stream");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let both = loop {
        let items = inbox_items(&base).await;
        if items.len() == 2 {
            break items;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the two questions were not both listed: {items:?}; log: {}",
            log.path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    log.record(format!("before the answer: {both:?}"));
    let sessions: Vec<&str> = both.iter().map(|(session, _)| session.as_str()).collect();
    assert_eq!(
        sessions,
        ["s-answered", "s-asks"],
        "vacuity guard: both questions wait before the answer"
    );
    let answered = both[0].1.clone();
    let waiting = both[1].clone();

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let event = next_event(&mut changes).await;
            log.record(format!("{:?}: {}", event.event, event.data));
            let data: serde_json::Value = serde_json::from_str(&event.data).unwrap_or_default();
            if event.event.as_deref() == Some("changed")
                && data["left"]
                    .as_array()
                    .is_some_and(|left| left.iter().any(|item| item == answered.as_str()))
            {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no `left` frame named the answered item within 15 s; log: {}",
            log.path.display()
        )
    });

    let after = inbox_items(&base).await;
    log.record(format!("after the answer: {after:?}"));
    assert_eq!(
        after,
        vec![waiting],
        "the answered item is gone and the unanswered one stays"
    );
    server.abort();
}
