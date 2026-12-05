// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Inbox cursors over the wire (`specs/REST-Service/API.md` § Inbox cursors,
//! FES-AREQ11; milestone FES-M13 of
//! `milestones/2026-11-03-Front-End-Surfaces.milestones.org`).
//!
//! - **One walk, every device.** `POST /api/v1/inbox/cursors/{name}/next`
//!   walks the selector's order, `…/prev` returns along the visited stack and
//!   wraps from the first item to the last, and a second client of the same
//!   user continues the same walk. Another user walks their own.
//! - **The wire shapes** the front-ends build on: the move answer, the
//!   `GET /api/v1/inbox?cursor=` position, the stream's `cursor` frame, and
//!   the refusals (a bad name, a bad body, a multi-tenant server).
//! - **Fast Next and Prev** (proposed): a press made against the current
//!   version lands on the item the front-end already switched to; a stale
//!   one follows the server's rules.
//! - **Durable.** A cursor lives in the server's store: a new server over the
//!   same database continues it.
//!
//! The walk's rules in full (laps, items that leave, the stack's bound) are
//! the unit tests of `src/inbox_cursors_tests.rs`; these check that the
//! routes apply them to the order `GET /api/v1/inbox` serves.
//!
//! # Mocks
//!
//! None: real servers over real HTTP on a real SQLite database (in memory).
//! A wait is made by appending the agent's question to a running session's
//! events, as a recorder's events arrive, and ended by cancelling it.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionAgentQuestionKind, SessionEvent, SessionStatus};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
    started: std::time::Instant,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-inbox-cursors");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self {
            path,
            file,
            started: std::time::Instant::now(),
        }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        // Each line carries the time since the test began, so a slow step
        // shows where the time went.
        let _ = writeln!(
            self.file,
            "[{:>6} ms] {}",
            self.started.elapsed().as_millis(),
            message.as_ref()
        );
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

/// A single-user server, and the first device talking to it.
struct Hub {
    harness: RestHarness,
    device: Device,
}

impl std::ops::Deref for Hub {
    type Target = Device;
    fn deref(&self) -> &Device {
        &self.device
    }
}

/// One client of a server (a front-end on one device), with its API key.
struct Device {
    base: String,
    key: String,
    client: reqwest::Client,
}

fn single_user_config(key: &str) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(key.to_string()),
        // As the inbox stream's own test configures it: a session secret
        // beside the API key.
        jwt_secret: Some(format!("cursor-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::SingleUser,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

impl Hub {
    async fn start() -> Self {
        let key = format!("cursor-key-{}", uuid::Uuid::new_v4().simple());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            single_user_config(&key),
        )
        .await;
        Self::of(harness, &key)
    }

    fn of(harness: RestHarness, key: &str) -> Self {
        let device = Device {
            base: format!("{}/api/v1", harness.rest_url),
            key: key.to_string(),
            client: reqwest::Client::new(),
        };
        Self { harness, device }
    }

    /// Another device of the same user: its own HTTP client.
    fn another_device(&self) -> Device {
        Device {
            base: self.base.clone(),
            key: self.key.clone(),
            client: reqwest::Client::new(),
        }
    }

    /// A server over `database`, as after a restart.
    async fn start_over(database: Arc<ah_local_db::Database>, key: &str) -> Self {
        let harness = RestHarness::start_with_config_and_database(
            Arc::new(TestTaskController::new()),
            single_user_config(key),
            database,
        )
        .await;
        Self::of(harness, key)
    }

    /// Make `count` sessions wait on a question, and return the inbox's
    /// order once it lists all of them.
    async fn waiting(&self, count: usize) -> Vec<String> {
        for n in 0..count {
            let session_id = self.start_session().await;
            self.harness
                .session_store
                .add_session_event(&session_id, question(&format!("Question {n}?")))
                .await
                .expect("the question");
        }
        self.order_of(count).await
    }

    async fn start_session(&self) -> String {
        let store = &self.harness.session_store;
        let session_id = store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let mut session = store.get_session(&session_id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Running;
        store.update_session(&session_id, &session).await.expect("run it");
        session_id
    }

    /// Cancel the session of `item`: its item leaves the inbox.
    async fn end(&self, item: &str) {
        let session_id = item.split('@').next().expect("an item names its session");
        let store = &self.harness.session_store;
        let mut session = store.get_session(session_id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Cancelled;
        store.update_session(session_id, &session).await.expect("cancel it");
    }

    /// The inbox's order once it lists `count` items.
    async fn order_of(&self, count: usize) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let inbox = self.inbox(None, None).await;
            let order = ids(&inbox["items"]);
            if order.len() == count {
                return order;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the inbox lists {count} items: {order:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Device {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// A request with the API key, as the user `user` (`X-User-Id`, the
    /// single-user server's cooperative user) when given.
    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        user: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut request = self.client.request(method, self.url(path));
        // A server without credentials (the mock) is sent none.
        if !self.key.is_empty() {
            request = request.header("authorization", format!("ApiKey {}", self.key));
        }
        if let Some(user) = user {
            request = request.header("x-user-id", user);
        }
        request
    }

    /// One press, as `user`, with `body` (none: an empty body).
    async fn press(
        &self,
        cursor: &str,
        dir: &str,
        user: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self.request(
            reqwest::Method::POST,
            &format!("/inbox/cursors/{cursor}/{dir}"),
            user,
        );
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("press");
        let status = response.status();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        (status, body)
    }

    /// `GET /api/v1/inbox`, with `?cursor=` when named.
    async fn inbox(&self, cursor: Option<&str>, user: Option<&str>) -> Value {
        let path = match cursor {
            Some(cursor) => format!("/inbox?cursor={cursor}"),
            None => "/inbox".to_string(),
        };
        let response = self.request(reqwest::Method::GET, &path, user).send().await.expect("inbox");
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        response.json::<Value>().await.expect("JSON")
    }
}

fn ids(items: &Value) -> Vec<String> {
    items
        .as_array()
        .expect("a list")
        .iter()
        .map(|item| {
            item["id"]
                .as_str()
                .map_or_else(|| item.as_str().expect("an id").to_string(), str::to_string)
        })
        .collect()
}

fn question(text: &str) -> SessionEvent {
    SessionEvent::agent_question(
        "q-1",
        SessionAgentQuestionKind::FreeForm,
        text,
        &[],
        u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now"),
    )
}

/// The id of the item a move landed on (`None`: nowhere to move).
fn landed(answer: &Value) -> Option<String> {
    answer["item"]["id"].as_str().map(str::to_string)
}

#[tokio::test]
async fn test_inbox_cursor_next_prev_walks_server_order_and_visited_stack() {
    let mut log = TestLog::new("walks_server_order");
    let hub = Hub::start().await;
    log.line("server started");

    // Negative control: with no items, next answers nothing and the cursor
    // is unchanged.
    let (status, empty) = hub.press("default", "next", None, None).await;
    log.line(format!("empty next: {status} {empty}"));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["item"], Value::Null);
    assert_eq!(empty["cursorVersion"], 0);
    assert_eq!(
        hub.inbox(Some("default"), None).await["cursor"]["cursorVersion"],
        0,
        "unchanged"
    );

    let order = hub.waiting(3).await;
    log.line(format!("order: {order:?}"));

    // A first device presses Next twice: the first two items, in order.
    let mut walked = Vec::new();
    for _ in 0..2 {
        let (status, answer) = hub.press("default", "next", None, None).await;
        log.line(format!("next: {status} {answer}"));
        assert_eq!(status, StatusCode::OK);
        walked.push(landed(&answer).expect("an item"));
    }
    assert_eq!(walked, order[..2]);

    // A second device of the same user continues from there: Next opens the
    // third item, not the first again (FES-AREQ11).
    let second = hub.another_device();
    let (_, third) = second.press("default", "next", None, None).await;
    assert_eq!(landed(&third), Some(order[2].clone()));
    assert_eq!(third["visitedDepth"], 2);
    assert_eq!(third["cursorVersion"], 3);

    // Prev returns along the visited stack, on either device.
    let (_, back) = hub.press("default", "prev", None, None).await;
    assert_eq!(landed(&back), Some(order[1].clone()));
    let (_, back) = second.press("default", "prev", None, None).await;
    assert_eq!(landed(&back), Some(order[0].clone()));
    // At the first item with nothing left on the stack, Prev wraps to the last.
    let (_, wrapped) = hub.press("default", "prev", None, None).await;
    log.line(format!("wrapped: {wrapped}"));
    assert_eq!(landed(&wrapped), Some(order[2].clone()));
    assert_eq!(wrapped["visitedDepth"], 0);

    // Another user's walk is their own, and a named cursor is the tool's own.
    let (_, theirs) = hub.press("default", "next", Some("someone-else"), None).await;
    assert_eq!(landed(&theirs), Some(order[0].clone()));
    let (_, tools) = hub.press("codetracer-probe", "next", None, None).await;
    assert_eq!(landed(&tools), Some(order[0].clone()));
    assert_eq!(
        hub.inbox(Some("default"), None).await["cursor"]["itemId"],
        order[2].as_str()
    );
}

#[tokio::test]
async fn test_inbox_events_stream_item_changes() {
    let mut log = TestLog::new("stream_item_changes");
    let hub = Hub::start().await;
    log.line("server started");
    let mut frames = Frames::open(&hub, None).await;
    assert_eq!(frames.next(Duration::from_secs(10)).await.event, "resync");

    // A session starts waiting: one item enters.
    let order = hub.waiting(1).await;
    let entered = frames
        .until(&mut log, |frame| {
            frame.data["entered"].as_array().is_some_and(|e| !e.is_empty())
        })
        .await;
    assert_eq!(ids(&entered.data["entered"]), order);

    // The wait ends: the item leaves.
    hub.end(&order[0]).await;
    let left = frames
        .until(&mut log, |frame| {
            frame.data["left"].as_array().is_some_and(|l| !l.is_empty())
        })
        .await;
    assert_eq!(ids(&left.data["left"]), order);
}

#[tokio::test]
async fn a_move_is_announced_at_once_on_the_movers_streams_only() {
    let mut log = TestLog::new("moves_announced");
    let hub = Hub::start().await;
    log.line("server started");
    let order = hub.waiting(4).await;
    let mut mine = Frames::open(&hub, None).await;
    let mut theirs = Frames::open(&hub, Some("someone-else")).await;
    assert_eq!(mine.next(Duration::from_secs(10)).await.event, "resync");
    assert_eq!(theirs.next(Duration::from_secs(10)).await.event, "resync");

    // Prev from a cursor never moved lands on the last item; the other
    // user's first Next lands on the first, so the two moves differ.
    let (_, answer) = hub.press("default", "prev", None, None).await;
    // Timed from the answer, not from the press: the press reads and ranks
    // the inbox, which on a loaded host takes seconds and is not what is
    // under test. The server publishes the move before it writes the answer,
    // so the frame is due at once; one coalesced behind the stream's inbox
    // reads would wait 250 ms and up to the one-second least interval.
    let answered = tokio::time::Instant::now();
    let frame = mine.until(&mut log, |frame| frame.data["cursors"].is_array()).await;
    log.line(format!(
        "announced {:?} after the answer: {}",
        answered.elapsed(),
        frame.data
    ));
    assert_eq!(frame.event, "changed");
    assert_eq!(frame.data["reasons"], json!(["cursor"]));
    assert_eq!(
        frame.data["cursors"],
        json!([{
            "name": "default",
            "itemId": order[3],
            "visitedDepth": 0,
            "cursorVersion": 1,
            "ahead": answer["ahead"],
        }]),
        "the frame carries the position the mover was answered"
    );
    // At once: not behind the inbox read's coalescing and least interval.
    assert!(
        answered.elapsed() < Duration::from_millis(900),
        "announced {:?} after the answer",
        answered.elapsed()
    );

    // The other user's stream says nothing of it: its next cursor frame is
    // its own user's move.
    let (_, own) = hub.press("default", "next", Some("someone-else"), None).await;
    assert_eq!(landed(&own), Some(order[0].clone()));
    let frame = theirs.until(&mut log, |frame| frame.data["cursors"].is_array()).await;
    assert_eq!(
        frame.data["cursors"][0]["itemId"],
        order[0].as_str(),
        "its own move, not the first user's"
    );
}

#[tokio::test]
async fn the_cursor_wire_shapes() {
    let mut log = TestLog::new("wire_shapes");
    let hub = Hub::start().await;
    log.line("server started");
    log.line(format!("server at {}", hub.base));
    let order = hub.waiting(4).await;

    // A cursor never moved: on nothing, and Prev from there lands on the last.
    let read = hub.inbox(Some("default"), None).await;
    log.line(format!("GET ?cursor: {}", read["cursor"]));
    assert_eq!(
        read["cursor"],
        json!({
            "name": "default",
            "itemId": null,
            "visitedDepth": 0,
            "cursorVersion": 0,
            "ahead": {"next": order[..3], "prev": [order[3], order[2], order[1]], "basedOn": 0},
        })
    );
    assert!(
        hub.inbox(None, None).await.get("cursor").is_none(),
        "no cursor without ?cursor="
    );

    let (status, answer) = hub.press("default", "next", None, Some(json!({}))).await;
    log.line(format!("next: {status} {answer}"));
    assert_eq!(status, StatusCode::OK);
    let mut keys = answer.as_object().expect("an object").keys().cloned().collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys,
        ["ahead", "cursorVersion", "item", "visitedDepth"],
        "exactly the spec's fields"
    );
    let listed = hub.inbox(None, None).await;
    assert_eq!(
        answer["item"], listed["items"][0],
        "the item as GET /api/v1/inbox lists it"
    );
    assert_eq!(
        answer["ahead"],
        json!({"next": order[1..4], "prev": [order[3], order[2], order[1]], "basedOn": 1})
    );

    // Refusals.
    for bad in ["Default", "a_b", &"a".repeat(65)] {
        let (status, _) = hub.press(bad, "next", None, None).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{bad:?} is not a cursor name"
        );
    }
    let (status, _) = hub
        .press(
            "default",
            "next",
            None,
            Some(json!({"landed_on": order[2]})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a misspelled field is refused, not ignored"
    );
    let response = hub
        .request(reqwest::Method::GET, "/inbox?cursor=Bad", None)
        .send()
        .await
        .expect("inbox");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        hub.inbox(Some("default"), None).await["cursor"]["cursorVersion"],
        1,
        "no refused press moved the cursor"
    );
}

#[tokio::test]
async fn a_press_lands_where_the_front_end_switched_while_its_version_is_current() {
    let mut log = TestLog::new("fast_presses");
    let hub = Hub::start().await;
    log.line("server started");
    let order = hub.waiting(4).await;

    // A burst from one `ahead`: press k sends basedOn + k - 1 and the id the
    // front-end switched to; each lands there.
    let ahead = hub.inbox(Some("default"), None).await["cursor"]["ahead"].clone();
    let based_on = ahead["basedOn"].as_u64().expect("basedOn");
    for (k, target) in ids(&ahead["next"]).iter().enumerate() {
        let body = json!({"expectedVersion": based_on + k as u64, "landedOn": target});
        let (_, answer) = hub.press("default", "next", None, Some(body)).await;
        log.line(format!("burst press {k}: {answer}"));
        assert_eq!(landed(&answer).as_ref(), Some(target));
    }

    // A front-end switched to the first item while its version was current
    // (its `ahead` predated a change): the server agrees with the screen,
    // not with its own rule, which goes on to the fourth.
    let version = hub.inbox(Some("default"), None).await["cursor"]["cursorVersion"]
        .as_u64()
        .expect("v");
    let (_, answer) = hub
        .press(
            "default",
            "next",
            None,
            Some(json!({"expectedVersion": version, "landedOn": order[0]})),
        )
        .await;
    assert_eq!(landed(&answer), Some(order[0].clone()));

    // A stale press follows the server's rule from where the cursor is: on
    // to the fourth item, the one this lap has not visited, whatever it names.
    let (_, answer) = hub
        .press(
            "default",
            "next",
            None,
            Some(json!({"expectedVersion": 0, "landedOn": order[1]})),
        )
        .await;
    log.line(format!("stale: {answer}"));
    assert_eq!(landed(&answer), Some(order[3].clone()));
}

#[tokio::test]
async fn a_cursor_outlives_the_server_that_moved_it() {
    let mut log = TestLog::new("outlives_restart");
    let hub = Hub::start().await;
    log.line("server started");
    let order = hub.waiting(3).await;
    hub.press("default", "next", None, None).await;
    let (_, moved) = hub.press("default", "next", None, None).await;
    assert_eq!(landed(&moved), Some(order[1].clone()));

    let database = Arc::clone(&hub.harness.db);
    let key = hub.key.clone();
    hub.harness.shutdown();
    let restarted = Hub::start_over(database, &key).await;
    log.line("restarted");
    let read = restarted.inbox(Some("default"), None).await;
    assert_eq!(read["cursor"]["itemId"], order[1].as_str());
    assert_eq!(read["cursor"]["cursorVersion"], 2);
    let (_, back) = restarted.press("default", "prev", None, None).await;
    assert_eq!(
        landed(&back),
        Some(order[0].clone()),
        "the visited stack survived too"
    );
}

#[tokio::test]
async fn a_multi_tenant_server_keeps_no_cursors() {
    let mut log = TestLog::new("multi_tenant");
    let secret = format!("cursor-secret-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(secret.clone()),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    log.line("server started");
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &ah_rest_server::auth::Claims {
            sub: "member".into(),
            exp: usize::try_from(chrono::Utc::now().timestamp() + 600).expect("exp"),
            iss: None,
            aud: None,
            org_id: Some(ah_local_db::DEFAULT_TENANT_ID.into()),
            project_id: None,
            roles: vec!["member".into()],
            active_team_id: None,
        },
        &jsonwebtoken::EncodingKey::from_secret(secret.as_ref()),
    )
    .expect("a token");
    let client = reqwest::Client::new();
    for dir in ["next", "prev"] {
        let response = client
            .post(format!(
                "{}/api/v1/inbox/cursors/default/{dir}",
                harness.rest_url
            ))
            .header("authorization", format!("Bearer {token}"))
            .send()
            .await
            .expect("press");
        log.line(format!("{dir}: {}", response.status()));
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{dir}");
    }
}

/// One SSE frame: its `event` and its `data` as JSON.
#[derive(Debug)]
struct Frame {
    event: String,
    data: Value,
}

/// The frames of an open `GET /api/v1/inbox/events`, in order.
struct Frames {
    response: reqwest::Response,
    buffer: String,
}

impl Frames {
    async fn open(hub: &Hub, user: Option<&str>) -> Self {
        let response = hub
            .request(reqwest::Method::GET, "/inbox/events", user)
            .send()
            .await
            .expect("stream");
        assert_eq!(response.status(), StatusCode::OK);
        Self {
            response,
            buffer: String::new(),
        }
    }

    /// The next frame with an `event` (keep-alive comments are skipped).
    async fn next(&mut self, limit: Duration) -> Frame {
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
                    return Frame {
                        event,
                        data: serde_json::from_str(&data).expect("a JSON frame"),
                    };
                }
                let chunk =
                    self.response.chunk().await.expect("bytes").expect("the stream stays open");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            }
        })
        .await
        .expect("a frame in time")
    }

    /// The first frame matching `wanted`, logging the others.
    async fn until(&mut self, log: &mut TestLog, wanted: impl Fn(&Frame) -> bool) -> Frame {
        loop {
            let frame = self.next(Duration::from_secs(40)).await;
            log.line(format!("frame: {} {}", frame.event, frame.data));
            if wanted(&frame) {
                return frame;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fleet scenarios (FES-M13's third deliverable): the mock server serves the
// cursors over a fleet scenario's inbox (`specs/Scenario-Format.md` § Fleet
// scenarios), so a front-end's tests can press Next and Prev against it.
// ---------------------------------------------------------------------------

/// The fleet runs at half the speed it is written: its items enter between
/// 0.5 s and 1 s, and the TUI session is removed at 60 s.
const FLEET_SPEED: f64 = 0.5;

/// When `inbox_walk.yaml` removes the TUI session, in scenario milliseconds.
const FLEET_REMOVAL_MS: u64 = 120_000;

/// The mock server playing `tests/scenarios/fleet/<name>.yaml`, as a [`Device`].
async fn mock_fleet(name: &str) -> (Device, tokio::task::JoinHandle<()>) {
    use ah_rest_server::mock_dependencies::{MockServerDependencies, ScenarioPlaybackOptions};
    let scenario = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/fleet")
        .join(format!("{name}.yaml"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let playback = ScenarioPlaybackOptions {
        speed_multiplier: FLEET_SPEED,
        ..ScenarioPlaybackOptions::with_files(vec![scenario])
    };
    let deps = MockServerDependencies::with_options(config.clone(), playback)
        .await
        .expect("mock dependencies");
    let server = ah_rest_server::Server::with_state(config, deps.into_state())
        .await
        .expect("server");
    let handle = tokio::spawn(async move {
        let _ = server.run().await;
    });
    let base = format!("http://{addr}/api/v1");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while reqwest::get(format!("{base}/healthz"))
        .await
        .map_or(true, |r| !r.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the mock did not come up"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // The mock takes no credentials, so none are sent.
    (
        Device {
            base,
            key: String::new(),
            client: reqwest::Client::new(),
        },
        handle,
    )
}

impl Device {
    /// The mock's fleet time (`GET /__mock__/state`, at the server root).
    async fn fleet_clock_ms(&self) -> u64 {
        let root = self.base.trim_end_matches("/api/v1");
        let state: Value = self
            .client
            .get(format!("{root}/__mock__/state"))
            .send()
            .await
            .expect("mock state")
            .json()
            .await
            .expect("mock state JSON");
        state["fleet"]["clockMs"].as_u64().expect("the mock plays a fleet")
    }

    /// The inbox's order once it lists exactly `count` items.
    async fn order_of(&self, count: usize, limit: Duration) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let order = ids(&self.inbox(None, None).await["items"]);
            if order.len() == count {
                return order;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the inbox lists {count} items: {order:?}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

#[tokio::test]
async fn the_mock_serves_the_cursors_over_a_fleet_scenarios_inbox() {
    use ah_rest_server::inbox_cursors::{Direction, Walk, step};
    let mut log = TestLog::new("mock_fleet_walk");
    let (mock, handle) = mock_fleet("inbox_walk").await;
    let order = mock.order_of(3, Duration::from_secs(20)).await;
    log.line(format!("order: {order:?}"));
    for (item, session) in order.iter().zip(["s-webui", "s-tui", "s-cli"].iter().cycle()) {
        log.line(format!(
            "{item} (a fleet session: {session}, in some order)"
        ));
    }

    // Two presses of Next walk the fleet's inbox in its order.
    let (status, first) = mock.press("default", "next", None, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (_, second) = mock.press("default", "next", None, None).await;
    assert_eq!(
        [landed(&first), landed(&second)],
        [Some(order[0].clone()), Some(order[1].clone())]
    );

    // The presses came before the removal, which is what the rest of the
    // test relies on. The fleet clock starts while the mock is still being
    // built, so on a slow host that is checked rather than assumed.
    let clock_ms = mock.fleet_clock_ms().await;
    log.line(format!("fleet clock after the presses: {clock_ms} ms"));
    assert!(
        clock_ms < FLEET_REMOVAL_MS,
        "the mock took until {clock_ms} ms of fleet time to answer two presses, past the \
         removal at {FLEET_REMOVAL_MS} ms: this host is too slow for inbox_walk.yaml"
    );

    // The fleet removes the TUI session at 120 s (60 s here): its item leaves.
    let after = mock.order_of(2, Duration::from_secs(120)).await;
    let gone = order.iter().find(|id| !after.contains(id)).expect("an item left").clone();
    assert!(
        gone.starts_with("s-tui@"),
        "the removed item is the TUI session's: {gone}"
    );

    // Prev follows the rules over the inbox as it is now: items that left
    // are skipped and discarded, and the cursor on one is on nothing.
    let walk = Walk {
        item_id: Some(order[1].clone()),
        visited: vec![order[0].clone()],
        lap_start: 0,
        version: 2,
    };
    let expected = step(&walk, &after, Direction::Prev).expect("somewhere to go");
    let (_, back) = mock.press("default", "prev", None, None).await;
    log.line(format!("prev after {gone} left: {back}"));
    assert_eq!(landed(&back), expected.item_id);
    assert_eq!(back["visitedDepth"], expected.visited.len());
    assert!(
        ids(&back["ahead"]["next"])
            .iter()
            .chain(ids(&back["ahead"]["prev"]).iter())
            .all(|id| id != &gone),
        "ahead never names an item that left"
    );
    handle.abort();
}
