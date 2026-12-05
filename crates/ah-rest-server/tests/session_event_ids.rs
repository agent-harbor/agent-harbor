// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's event stream numbers its timeline events once, the same way
//! live and in replay, so a client resumes after the last id it read
//! (`specs/REST-Service/API.md`, the event hub's "Late joiners" rule: a
//! subscriber names the last sequence number it holds, and the handover from
//! history to live has no gap and no duplicate).
//!
//! Issue `issues/2026-11-27-a-sessions-event-stream-numbers-and-resumes-its-events-differently-on-the-daemon-than-on-a-fresh-server.org`:
//! on a fresh `ah server start` the live stream gave only its first frame an
//! id, and the replay put an event with a whole-second timestamp ahead of
//! two events sent before it.
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`, the
//! store a fresh server uses) serves the stream; the events are written
//! through the store, as the executor writes them.
//!
//! Run: `cargo nextest run -p ah-rest-server --test session_event_ids`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{CreateTaskRequest, SessionEvent, SessionLogEvent, SessionLogLevel};
use ah_rest_client::event_stream::{EventStream, SseItem};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions};
use ah_rest_server::models::SessionStore;
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use futures::StreamExt;

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-session-event-ids");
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

/// A log event with an explicit timestamp, so the test controls the order a
/// sort by time would give.
fn log_event(message: &str, timestamp: u64) -> SessionEvent {
    SessionEvent::Log(SessionLogEvent {
        level: SessionLogLevel::Info,
        message: message.as_bytes().to_vec(),
        tool_execution_id: None,
        timestamp,
    })
}

/// One timeline frame as the client reads it: its id and its log message.
type Frame = (Option<String>, String);

/// The next `n` log frames of `stream` (other frames, such as the session's
/// status and derived publications, are read and skipped).
async fn log_frames(stream: &mut EventStream, n: usize, log: &mut TestLog) -> Vec<Frame> {
    let mut frames = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while frames.len() < n {
            match stream.next().await {
                Some(Ok(SseItem::Event(event))) => {
                    log.record(format!(
                        "{:?} id={:?}: {}",
                        event.event, event.id, event.data
                    ));
                    let value: serde_json::Value =
                        serde_json::from_str(&event.data).unwrap_or_default();
                    if value["type"] == "log" {
                        let message = value["message"].as_str().unwrap_or_default().to_string();
                        frames.push((event.id.clone(), message));
                    }
                }
                Some(Ok(SseItem::Comment(_))) => {}
                other => panic!("the stream ended: {other:?}"),
            }
        }
    })
    .await
    .expect("the log frames within 20 s");
    frames
}

/// The real store a fresh server uses (`DefaultServerDependencies`), which
/// serves a session's stream from its topic (HHP-M4), at its base URL.
async fn real_server(
    temp: &std::path::Path,
) -> (String, Arc<dyn SessionStore>, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.join("server.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    serve(config, deps.into_state()).await
}

/// The mock server (`MockServerDependencies`, FES-M1), whose store keeps no
/// topics, so its sessions are served by the legacy stream: the stream a
/// front-end's tests read.
async fn mock_server() -> (String, Arc<dyn SessionStore>, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        ..ServerConfig::default()
    };
    let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/fleet/single_session.yaml");
    let deps = MockServerDependencies::with_options(
        config.clone(),
        ScenarioPlaybackOptions::with_files(vec![scenario]),
    )
    .await
    .expect("mock dependencies");
    serve(config, deps.into_state()).await
}

async fn serve(
    config: ServerConfig,
    state: ah_rest_server::state::AppState,
) -> (String, Arc<dyn SessionStore>, tokio::task::JoinHandle<()>) {
    let store = state.session_store.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    (base, store, serving)
}

/// Live, every timeline frame carries an id, the ids count up by one, and
/// they are the ids the replay of the same session gives the same events, in
/// the same order (event order, not time order: the third event's timestamp
/// is in whole seconds, earlier than the two before it). A resume after an
/// id delivers exactly the events after it. Vacuity guard: the replay is read
/// only after every event was written, so it is served from the stored
/// history; negative control: a resume after the last id delivers none.
async fn check_ids(base: &str, store: &Arc<dyn SessionStore>, log: &mut TestLog) {
    let request: CreateTaskRequest = serde_json::from_value(serde_json::json!({
        "prompt": "event ids probe",
        "repo": {"mode": "none"},
        "runtime": {"type": "local"},
        "agents": [{"type": "claude", "version": "latest", "count": 1}],
        "output": {"format": "text", "flavor": "native"}
    }))
    .expect("a task request");
    let session_id = store.create_session(&request).await.expect("create").remove(0);
    log.record(format!("session {session_id}"));
    let api = RestClient::from_url(base, AuthConfig::default()).expect("client");
    let path = format!("/api/v1/sessions/{session_id}/events");

    // Live: subscribe, then write four events. The third has a whole-second
    // timestamp before the first two's.
    let mut live = api.open_event_stream(&path).await.expect("live stream");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let base_ms: u64 = 1_795_000_000_000;
    for event in [
        log_event("first", base_ms + 329),
        log_event("second", base_ms + 527),
        log_event("third, whole seconds", base_ms),
        log_event("fourth", base_ms + 600),
    ] {
        store.add_session_event(&session_id, event).await.expect("add event");
    }
    let live_frames = log_frames(&mut live, 4, log).await;
    drop(live);
    log.record(format!("live: {live_frames:?}"));

    let messages: Vec<&str> = live_frames.iter().map(|(_, message)| message.as_str()).collect();
    assert_eq!(
        messages,
        ["first", "second", "third, whole seconds", "fourth"]
    );
    let path_of_log = log.path.display().to_string();
    let ids: Vec<u64> = live_frames
        .iter()
        .map(|(id, message)| {
            id.as_deref()
                .unwrap_or_else(|| {
                    panic!("live frame {message:?} carries no id; log: {path_of_log}")
                })
                .rsplit(['.', '-'])
                .next()
                .and_then(|seq| seq.parse().ok())
                .unwrap_or_else(|| panic!("live frame id {id:?} has no sequence number"))
        })
        .collect();
    assert!(
        ids.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "live ids do not count up by one: {ids:?}"
    );

    // Replay: the same events, ids and order, from the stored history.
    let mut replay = api.open_event_stream(&path).await.expect("replay stream");
    let replay_frames = log_frames(&mut replay, 4, log).await;
    drop(replay);
    log.record(format!("replay: {replay_frames:?}"));
    assert_eq!(
        replay_frames, live_frames,
        "the replay numbers or orders the events differently; log: {path_of_log}"
    );

    // Resume after the second event's id: the third and fourth, nothing else.
    let second_id = live_frames[1].0.clone().expect("id");
    let mut resumed = api
        .open_event_stream(&format!("{path}?after={second_id}"))
        .await
        .expect("resumed stream");
    let resumed_frames = log_frames(&mut resumed, 2, log).await;
    drop(resumed);
    assert_eq!(
        resumed_frames,
        live_frames[2..].to_vec(),
        "the resume is not exact"
    );

    // Negative control: after the last id, none of the four is sent again.
    let last_id = live_frames[3].0.clone().expect("id");
    let mut after_last = api
        .open_event_stream(&format!("{path}?after={last_id}"))
        .await
        .expect("stream after the last id");
    let none =
        tokio::time::timeout(Duration::from_secs(2), log_frames(&mut after_last, 1, log)).await;
    assert!(
        none.is_err(),
        "a log frame was resent after the last id: {none:?}"
    );
}

/// The real store, served from the session's topic.
///
/// @tag ah-rest-server sse
/// @spec specs/REST-Service/API.md#session-events
#[tokio::test(flavor = "multi_thread")]
async fn live_and_replayed_frames_carry_the_same_ids_in_event_order() {
    let mut log = TestLog::new("same_ids");
    let temp = tempfile::tempdir().expect("tempdir");
    let (base, store, serving) = real_server(temp.path()).await;
    check_ids(&base, &store, &mut log).await;
    serving.abort();
}

/// The mock server's store, served by the legacy stream: its live frames
/// carried no id and its replay was sorted by time before this fix.
///
/// @tag ah-rest-server sse
/// @spec specs/REST-Service/API.md#session-events
#[tokio::test(flavor = "multi_thread")]
async fn the_legacy_stream_numbers_live_frames_as_its_replay_does() {
    let mut log = TestLog::new("legacy_ids");
    let (base, store, serving) = mock_server().await;
    check_ids(&base, &store, &mut log).await;
    serving.abort();
}
