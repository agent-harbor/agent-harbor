// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FES-M2 (`milestones/2026-11-03-Front-End-Surfaces.milestones.org`) and
//! `specs/Session-Lifecycle.md` § Every Session on the Lifecycle Feed,
//! "Through the local daemon": the local daemon is a front-end's default
//! server, so its own `GET /api/v1/session-lifecycle/events` carries the
//! sessions of its federated fleet index (OPERATOR DIRECTION, Note 373), each
//! with its `originFrontEnd`, and their removal.
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`)
//! serves the feed through its real router, and the real relay
//! (`ah_rest_server::fleet_lifecycle_relay`) records into its real journal.
//! The one stand-in is the [`FleetUpstream`] the daemon runtime installs: the
//! real one (`ah_server::fleet_tasks::UpstreamBroker`) serves its lifecycle
//! index, which needs a running hub.
//!
//! Run: `just test-rust-package-focused ah-rest-server --test fleet_lifecycle_relay`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::OriginFrontEnd;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, FleetServer, Session,
    SessionLifecycleEvent, SessionLifecycleKind, SessionLifecycleResync, SessionStatus,
    TASK_SERVER_LABEL,
};
use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::fleet_lifecycle_relay::spawn_fleet_lifecycle_relay;
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    fleet_upstream::{
        FleetEventFrame, FleetSession, FleetSessionChange, FleetUpstream, FleetUpstreamError,
    },
    handlers::fleet_sessions::session_from_fleet,
};
use async_trait::async_trait;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::stream::BoxStream;

const FEED: &str = "/api/v1/session-lifecycle/events";
/// A session the hub holds that the daemon's index does not list.
const UNINDEXED: &str = "s-m4-unindexed";

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-fleet-lifecycle-relay");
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

/// One hub whose index the test edits: `rows` is what the index lists, and
/// every change the test sends goes to the one follower.
struct OneHub {
    rows: Mutex<Vec<FleetSession>>,
    changes: Mutex<Option<mpsc::UnboundedReceiver<FleetSessionChange>>>,
    /// Every `(server, session)` the daemon asked the hub for.
    asked: Mutex<Vec<(String, String)>>,
    /// Every `(session, query)` the daemon asked the hub's history for.
    history_asked: Mutex<Vec<(String, Option<String>)>>,
    /// Every `(session, last event id)` the daemon followed on the hub.
    events_asked: Mutex<Vec<(String, Option<String>)>>,
}

fn row(session_id: &str, status: SessionStatus, origin: OriginFrontEnd) -> FleetSession {
    FleetSession {
        server: "hub".to_string(),
        session_id: session_id.to_string(),
        executor: None,
        status,
        agent: Some("claude".to_string()),
        repo: None,
        created_at: None,
        updated_at: None,
        ended_at: None,
        origin_front_end: origin,
        host: None,
        title: None,
        description: None,
        handle: None,
        branch: None,
        withheld: Vec::new(),
    }
}

#[async_trait]
impl FleetUpstream for OneHub {
    fn servers(&self) -> Vec<FleetServer> {
        vec![FleetServer {
            name: "hub".to_string(),
            url: "http://hub.invalid:39030".to_string(),
            state: "online".to_string(),
        }]
    }

    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    async fn create_task(
        &self,
        server: &str,
        _request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    fn sessions(&self) -> Vec<FleetSession> {
        self.rows.lock().unwrap().clone()
    }

    /// The hub's own view of a session its index does not list yet: m4's
    /// `UNINDEXED`, which runs on host `m4`.
    async fn session(&self, server: &str, session_id: &str) -> Result<Session, FleetUpstreamError> {
        self.asked.lock().unwrap().push((server.to_string(), session_id.to_string()));
        if server != "hub" || session_id != UNINDEXED {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        }
        let mut entry = row(UNINDEXED, SessionStatus::Running, OriginFrontEnd::Cli);
        entry.host = Some("m4".to_string());
        let mut session = session_from_fleet(&entry);
        session.task.labels.clear();
        Ok(session)
    }

    /// The hub's own history page of a session, marked so the test can see
    /// it was relayed unchanged.
    async fn session_history_page(
        &self,
        server: &str,
        session_id: &str,
        query: Option<&str>,
    ) -> Result<serde_json::Value, FleetUpstreamError> {
        self.history_asked
            .lock()
            .unwrap()
            .push((session_id.to_string(), query.map(str::to_string)));
        if server != "hub" {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        }
        Ok(serde_json::json!({
            "events": [{"type": "log", "level": "info", "message": "from the hub", "timestamp": 1}],
            "has_more": false,
            "oldest_timestamp": 1,
            "total_count": 1,
        }))
    }

    /// The hub's own event stream of a session: two frames after the cursor,
    /// with the hub's ids.
    async fn session_events(
        &self,
        server: &str,
        session_id: &str,
        _query: Option<&str>,
        last_event_id: Option<&str>,
    ) -> Result<BoxStream<'static, FleetEventFrame>, FleetUpstreamError> {
        self.events_asked
            .lock()
            .unwrap()
            .push((session_id.to_string(), last_event_id.map(str::to_string)));
        if server != "hub" {
            return Err(FleetUpstreamError::UnknownServer(server.to_string()));
        }
        let frame = |id: &str, message: &str| {
            FleetEventFrame {
            event: Some("session".to_string()),
            id: Some(id.to_string()),
            data: serde_json::json!({"type": "log", "level": "info", "message": message, "timestamp": 1})
                .to_string(),
        }
        };
        Ok(Box::pin(futures::stream::iter(vec![
            frame("7", "seventh"),
            frame("8", "eighth"),
        ])))
    }

    fn session_changes(&self) -> BoxStream<'static, FleetSessionChange> {
        match self.changes.lock().unwrap().take() {
            Some(receiver) => Box::pin(receiver),
            None => Box::pin(futures::stream::empty()),
        }
    }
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

/// One relayed change: (kind, session, front-end, host).
type Change = (SessionLifecycleKind, String, OriginFrontEnd, Option<String>);

/// The next `lifecycle` frame, as a [`Change`].
async fn next_change(stream: &mut EventStream, log: &mut TestLog) -> Change {
    loop {
        let event = next_event(stream).await;
        log.record(format!("{:?}: {}", event.event, event.data));
        if event.event.as_deref() == Some("lifecycle") {
            let frame: SessionLifecycleEvent = serde_json::from_str(&event.data).expect("frame");
            return (
                frame.kind,
                frame.session_id,
                frame.origin_front_end,
                frame.host,
            );
        }
    }
}

/// The feed from the journal's first change (`after=<epoch>-0`), so the
/// relay's first reading of the index, made as it starts, is replayed.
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

/// The daemon's own lifecycle feed carries its fleet index: a session the
/// index lists when the relay starts and one that appears later are
/// announced with their front-ends; a status change and a removal follow;
/// a rebuilt index that no longer lists a session removes it. Each frame
/// names the host the session runs on, and `GET /api/v1/sessions/{id}` of a
/// session the index does not list yet asks the hub.
///
/// Vacuity guard: asserts the exact sequence of relayed changes, and that the
/// feed carried none of them before the relay started (the server does not
/// put fleet sessions on its feed by itself).
///
/// @tag front-end-surfaces
/// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
#[tokio::test(flavor = "multi_thread")]
async fn test_daemon_lifecycle_feed_carries_its_federated_fleet() {
    let mut log = TestLog::new("carries_fleet");
    let (send, receive) = mpsc::unbounded();
    let hub = Arc::new(OneHub {
        rows: Mutex::new(vec![row(
            "s-tui",
            SessionStatus::Running,
            OriginFrontEnd::Tui,
        )]),
        changes: Mutex::new(Some(receive)),
        asked: Mutex::new(Vec::new()),
        history_asked: Mutex::new(Vec::new()),
        events_asked: Mutex::new(Vec::new()),
    });

    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    config.fleet_upstream.install(hub.clone());
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let state = deps.into_state();
    let store = state.session_store.clone();
    let journal = store.session_lifecycle().expect("the daemon's store keeps a journal");
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    assert_eq!(
        journal.head(),
        0,
        "the feed carried changes before the relay started"
    );
    let relay = spawn_fleet_lifecycle_relay(store, hub.clone()).expect("relay");
    let mut feed = feed_from_the_start(&base).await;
    let mut seen = vec![next_change(&mut feed, &mut log).await];

    // Item 7 of the daemon federation issue: a fleet session's history is its
    // server's, relayed unchanged with the caller's query; before, the daemon
    // answered 404.
    let history = reqwest::get(format!(
        "{base}/api/v1/sessions/s-tui/events/history?limit=5"
    ))
    .await
    .expect("history");
    let history_status = history.status().as_u16();
    let history_body: serde_json::Value = history.json().await.unwrap_or_default();
    log.record(format!("history: {history_status} {history_body}"));
    assert_eq!(
        history_status, 200,
        "a fleet session's history is not relayed: {history_body}"
    );
    assert_eq!(history_body["events"][0]["message"], "from the hub");
    assert_eq!(history_body["total_count"], 1);
    assert_eq!(
        hub.history_asked.lock().unwrap().clone(),
        vec![("s-tui".to_string(), Some("limit=5".to_string()))],
        "the hub was not asked for the session's page with the caller's query"
    );

    // Item 7, part 2: a fleet session's event stream is its server's,
    // resumed after the follower's last id, each frame with the server's id;
    // before, the daemon sent one status frame from its index.
    let api = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let mut resume = reqwest::header::HeaderMap::new();
    resume.insert(
        "last-event-id",
        reqwest::header::HeaderValue::from_static("6"),
    );
    let mut relayed = api
        .open_event_stream_with_headers("/api/v1/sessions/s-tui/events", resume)
        .await
        .expect("the fleet session's events");
    let mut relayed_frames = Vec::new();
    while relayed_frames.len() < 2 {
        match tokio::time::timeout(Duration::from_secs(10), relayed.next()).await {
            Ok(Some(Ok(SseItem::Event(event)))) => {
                log.record(format!(
                    "relayed {:?} id={:?}: {}",
                    event.event, event.id, event.data
                ));
                relayed_frames.push((event.id.clone(), event.data.contains("seventh")));
            }
            Ok(Some(Ok(SseItem::Comment(_)))) => {}
            other => panic!("the relayed stream ended: {other:?}"),
        }
    }
    drop(relayed);
    assert_eq!(
        relayed_frames,
        vec![
            (Some("7".to_string()), true),
            (Some("8".to_string()), false)
        ],
        "the hub's frames were not relayed with their ids"
    );
    assert_eq!(
        hub.events_asked.lock().unwrap().clone(),
        vec![("s-tui".to_string(), Some("6".to_string()))],
        "the hub was not asked to resume after the follower's last id"
    );
    let indexed = reqwest::get(format!("{base}/api/v1/sessions/s-tui")).await.expect("get");
    let indexed_status = indexed.status().as_u16();
    log.record(format!(
        "indexed: {indexed_status} {}",
        indexed.text().await.unwrap_or_default()
    ));
    assert_eq!(
        indexed_status, 200,
        "an indexed fleet session is not answered"
    );

    let lite = |status| FleetSession {
        host: Some("home-pc".to_string()),
        title: Some("fix the parser".to_string()),
        branch: Some("fes/parser".to_string()),
        withheld: vec!["workspace".to_string()],
        ..row("s-lite", status, OriginFrontEnd::AhLite)
    };
    hub.rows.lock().unwrap().push(lite(SessionStatus::Running));
    send.unbounded_send(FleetSessionChange::Upserted(Box::new(lite(
        SessionStatus::Running,
    ))))
    .unwrap();
    seen.push(next_change(&mut feed, &mut log).await);

    // Note 437: a fleet session is listed with what its server shows it as
    // (title, branch) and says what is withheld, not as a host and an id.
    let list: serde_json::Value = reqwest::get(format!("{base}/api/v1/sessions"))
        .await
        .expect("list")
        .json()
        .await
        .expect("json");
    let listed = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == "s-lite")
        .cloned()
        .expect("s-lite is listed");
    log.record(format!("listed s-lite: {listed}"));
    assert_eq!(listed["task"]["prompt"], "fix the parser");
    assert_eq!(listed["vcs"]["branch"], "fes/parser");
    assert_eq!(listed["withheld"], serde_json::json!(["workspace"]));

    hub.rows.lock().unwrap()[1] = lite(SessionStatus::Completed);
    send.unbounded_send(FleetSessionChange::Upserted(Box::new(lite(
        SessionStatus::Completed,
    ))))
    .unwrap();
    seen.push(next_change(&mut feed, &mut log).await);

    hub.rows.lock().unwrap().retain(|row| row.session_id != "s-lite");
    send.unbounded_send(FleetSessionChange::Removed {
        server: "hub".to_string(),
        session_id: "s-lite".to_string(),
    })
    .unwrap();
    seen.push(next_change(&mut feed, &mut log).await);

    hub.rows.lock().unwrap().clear();
    send.unbounded_send(FleetSessionChange::Rebuilt).unwrap();
    seen.push(next_change(&mut feed, &mut log).await);

    use SessionLifecycleKind::*;
    let hub_host = || Some("hub".to_string());
    let home_pc = || Some("home-pc".to_string());
    assert_eq!(
        seen,
        vec![
            // The hub did not say where s-tui runs: the server listing it.
            (
                SessionCreated,
                "s-tui".to_string(),
                OriginFrontEnd::Tui,
                hub_host()
            ),
            (
                SessionCreated,
                "s-lite".to_string(),
                OriginFrontEnd::AhLite,
                home_pc()
            ),
            (
                SessionCompleted,
                "s-lite".to_string(),
                OriginFrontEnd::AhLite,
                home_pc()
            ),
            (
                SessionRemoved,
                "s-lite".to_string(),
                OriginFrontEnd::AhLite,
                home_pc()
            ),
            (
                SessionRemoved,
                "s-tui".to_string(),
                OriginFrontEnd::Tui,
                hub_host()
            ),
        ]
    );

    // A session the index does not list yet is still answered: the hub is
    // asked, and the answer names its server and its real host. An id no
    // server holds is still 404 (negative control).
    let response = reqwest::get(format!("{base}/api/v1/sessions/{UNINDEXED}")).await.expect("get");
    let status = response.status().as_u16();
    let body = response.text().await.expect("body");
    log.record(format!("unindexed: {status} {body}"));
    let asked = hub.asked.lock().unwrap().clone();
    assert_eq!(
        status, 200,
        "the unindexed session is not answered: {body}; the hub was asked {asked:?}"
    );
    let unindexed: serde_json::Value = serde_json::from_str(&body).expect("json");
    log.record(format!("unindexed: {unindexed}"));
    assert_eq!(unindexed["id"], UNINDEXED);
    assert_eq!(unindexed["workspace"]["host"], "m4");
    assert_eq!(unindexed["task"]["labels"][TASK_SERVER_LABEL], "hub");
    let missing = reqwest::get(format!("{base}/api/v1/sessions/s-nowhere")).await.expect("get");
    assert_eq!(missing.status().as_u16(), 404);
    assert_eq!(journal.head(), 5, "a relayed change was journalled twice");
    relay.abort();
    serving.abort();
}
