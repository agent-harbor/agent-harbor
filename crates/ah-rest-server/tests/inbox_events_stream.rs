// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `GET /api/v1/inbox/events`, the inbox's change stream (Hub Hot-Path
//! Performance HHP-M3; `specs/REST-Service/API.md` § The inbox stream).
//!
//! - **Credentials.** The stream accepts exactly what `GET /api/v1/inbox`
//!   accepts, for each kind of credential a daemon's fleet connection carries
//!   (a catalog entry's `ApiKey`, or a stored login session's `Bearer` JWT),
//!   and refuses what it refuses (none).
//! - **A long-lived connection notifies.** On one open connection, after its
//!   `resync`, a session that starts waiting arrives as a `changed` frame
//!   naming the new item, the item `GET /api/v1/inbox` then lists; answering
//!   cancelling the session arrives as a `changed` frame naming it as `left`.
//!
//! # Mocks
//!
//! None: a real server over real HTTP on a real SQLite database; the wait is
//! made by appending the agent's question to the session's events, as a
//! recorder's events arrive.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionAgentQuestionKind, SessionEvent, SessionStatus};
use ah_rest_server::ServerConfig;
use ah_rest_server::auth::Claims;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use jsonwebtoken::{EncodingKey, Header};
use serde_json::Value;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-inbox-events-stream");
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
    id: String,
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
    /// within `limit`.
    async fn next(&mut self, limit: Duration) -> Frame {
        tokio::time::timeout(limit, async {
            loop {
                if let Some(end) = self.buffer.find("\n\n") {
                    let block = self.buffer[..end].to_string();
                    self.buffer.drain(..end + 2);
                    let mut event = String::new();
                    let mut id = String::new();
                    let mut data = String::new();
                    for line in block.lines() {
                        if let Some(value) = line.strip_prefix("event:") {
                            event = value.trim().to_string();
                        } else if let Some(value) = line.strip_prefix("id:") {
                            id = value.trim().to_string();
                        } else if let Some(value) = line.strip_prefix("data:") {
                            data.push_str(value.trim());
                        }
                    }
                    if event.is_empty() {
                        continue;
                    }
                    let data = serde_json::from_str(&data).expect("a JSON frame");
                    return Frame { event, id, data };
                }
                let chunk =
                    self.response.chunk().await.expect("bytes").expect("the stream stays open");
                self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            }
        })
        .await
        .expect("a frame in time")
    }

    /// The next frame with an `event` within `limit`, or `None` when none
    /// arrives in time (for the negative controls: a change that changed
    /// nothing must not wake the stream).
    async fn try_next(&mut self, limit: Duration) -> Option<Frame> {
        let until = tokio::time::Instant::now() + limit;
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block = self.buffer[..end].to_string();
                if block.lines().any(|line| line.starts_with("event:")) {
                    return Some(self.next(Duration::from_secs(1)).await);
                }
                self.buffer.drain(..end + 2);
                continue;
            }
            let left = until.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, self.response.chunk()).await {
                Ok(chunk) => {
                    let chunk = chunk.expect("bytes").expect("the stream stays open");
                    self.buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
                }
                Err(_) => return None,
            }
        }
    }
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

#[tokio::test]
async fn the_inbox_stream_takes_the_inbox_credentials_and_notifies_on_one_connection() {
    let mut log = TestLog::new("the_inbox_stream_notifies");
    let key = format!("fleet-key-{}", uuid::Uuid::new_v4().simple());
    let jwt_secret = format!("session-secret-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(key.clone()),
        jwt_secret: Some(jwt_secret.clone()),
        deployment_mode: DeploymentMode::SingleUser,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let bearer = jsonwebtoken::encode(
        &Header::default(),
        &Claims {
            sub: "operator".into(),
            exp: usize::try_from(chrono::Utc::now().timestamp() + 600).expect("exp"),
            iss: None,
            aud: None,
            org_id: Some(ah_local_db::DEFAULT_TENANT_ID.into()),
            project_id: None,
            roles: vec![],
            active_team_id: None,
        },
        &EncodingKey::from_secret(jwt_secret.as_ref()),
    )
    .expect("a session token");
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{}/api/v1{path}", harness.rest_url);

    // The same answer as GET /inbox, for every kind of credential.
    let credentials = [
        ("api key", Some(format!("ApiKey {key}"))),
        ("bearer", Some(format!("Bearer {bearer}"))),
        ("none", None),
    ];
    for (kind, authorization) in &credentials {
        let get = |path: &'static str| {
            let mut request = client.get(url(path));
            if let Some(authorization) = authorization {
                request = request.header("authorization", authorization);
            }
            request.send()
        };
        let inbox = get("/inbox").await.expect("inbox").status();
        let stream = get("/inbox/events").await.expect("stream");
        log.line(format!(
            "{kind}: /inbox {inbox}, /inbox/events {}",
            stream.status()
        ));
        assert_eq!(
            stream.status(),
            inbox,
            "{kind}: the stream answers as the inbox does"
        );
        if stream.status().is_success() {
            assert!(
                stream.headers()["content-type"]
                    .to_str()
                    .expect("type")
                    .starts_with("text/event-stream"),
                "{kind}: an event stream"
            );
            let first = Frames::new(stream).next(Duration::from_secs(10)).await;
            assert_eq!(
                first.event, "resync",
                "{kind}: the stream starts with a resync"
            );
            assert_eq!(first.data["reason"], "connected");
            assert_eq!(first.data["seq"], 1);
            assert!(first.id.ends_with(":1"), "{kind}: ids are <epoch>:<seq>");
        }
    }
    assert!(
        !client
            .get(url("/inbox/events"))
            .send()
            .await
            .expect("refused")
            .status()
            .is_success(),
        "a request without credentials is refused"
    );

    // One long-lived connection, as a daemon's scheduler keeps it.
    let mut frames = Frames::new(
        client
            .get(url("/inbox/events"))
            .header("authorization", format!("ApiKey {key}"))
            .header("last-event-id", "an-older-epoch:7")
            .send()
            .await
            .expect("stream"),
    );
    let resync = frames.next(Duration::from_secs(10)).await;
    assert_eq!(
        (resync.event.as_str(), &resync.data["reason"]),
        ("resync", &Value::from("reconnected"))
    );

    // A session starts waiting on a question.
    let session_id = harness
        .session_store
        .create_session(&RestHarness::sample_task_request())
        .await
        .expect("create a session")
        .into_iter()
        .next()
        .expect("a session");
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read")
        .expect("the session");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("run it");
    harness
        .session_store
        .add_session_event(&session_id, question("Which branch?"))
        .await
        .expect("the question");
    let entered = loop {
        let frame = frames.next(Duration::from_secs(40)).await;
        log.line(format!("frame: {} {}", frame.event, frame.data));
        assert_eq!(frame.event, "changed", "only changes follow the resync");
        if frame.data["entered"].as_array().is_some_and(|items| !items.is_empty()) {
            break frame;
        }
    };
    let item = entered.data["entered"][0].as_str().expect("an item id").to_string();
    assert!(
        item.starts_with(&format!("{session_id}@")),
        "the new item is the session's wait: {item}"
    );
    assert!(entered.data["seq"].as_u64().expect("seq") >= 2);
    let listed = client
        .get(url("/inbox"))
        .header("authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("inbox")
        .json::<Value>()
        .await
        .expect("JSON");
    assert!(
        listed["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|listed| listed["id"] == item.as_str()),
        "GET /inbox lists the item the stream named"
    );

    // The session is cancelled: its item leaves. (A question outlives the
    // agent's execution, so only a cancel or a reclaim dismisses it:
    // `crate::inbox::status_ends_wait`.)
    session.session.status = SessionStatus::Cancelled;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("cancel it");
    loop {
        let frame = frames.next(Duration::from_secs(40)).await;
        log.line(format!("frame: {} {}", frame.event, frame.data));
        if frame.data["left"]
            .as_array()
            .is_some_and(|items| items.iter().any(|left| left == item.as_str()))
        {
            assert!(
                frame.data["reasons"].as_array().expect("reasons").iter().any(|r| r == "left"),
                "the frame says why"
            );
            break;
        }
    }

    // Hub Hot-Path Performance L9: a session placed on an executor after it
    // was created is published on the lifecycle feed with its status
    // unchanged. The inbox is not changed by it, and the stream says nothing.
    let placed = harness
        .session_store
        .create_session(&RestHarness::sample_task_request())
        .await
        .expect("create a session")
        .into_iter()
        .next()
        .expect("a session");
    let mut running = harness
        .session_store
        .get_session(&placed)
        .await
        .expect("read")
        .expect("the session");
    running.session.status = SessionStatus::Running;
    harness.session_store.update_session(&placed, &running).await.expect("run it");
    // The stream reads the inbox after those changes and finds it unchanged.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let journal = harness.session_store.session_lifecycle().expect("a journal");
    let before = journal.head();
    journal.executor_placed(&placed, "exec-a");
    assert_eq!(
        journal.head(),
        before + 1,
        "the executor change is published"
    );
    let quiet =
        tokio::time::timeout(Duration::from_secs(3), frames.next(Duration::from_secs(10))).await;
    if let Ok(frame) = &quiet {
        log.line(format!(
            "frame after the executor change: {} {}",
            frame.event, frame.data
        ));
    }
    assert!(
        quiet.is_err(),
        "an executor-only change sends no inbox frame"
    );
}

/// HHP-M3 (`specs/REST-Service/API.md` § The inbox stream; § Claim an inbox
/// item). A claim taken on this server's own item, its renewal and its
/// release each wake the inbox stream at once: a `changed` frame for the
/// claim, naming the item, well within the stream's 30 s re-read without a
/// signal.
///
/// @spec specs/REST-Service/API.md#inbox-stream
#[tokio::test]
async fn a_claim_taken_renewed_and_released_here_wakes_the_inbox_stream() {
    let mut log = TestLog::new("a_claim_wakes_the_inbox_stream");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        deployment_mode: DeploymentMode::SingleUser,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{}/api/v1{path}", harness.rest_url);
    let mut frames = Frames::new(client.get(url("/inbox/events")).send().await.expect("stream"));
    assert_eq!(frames.next(Duration::from_secs(10)).await.event, "resync");

    let session_id = harness
        .session_store
        .create_session(&RestHarness::sample_task_request())
        .await
        .expect("create a session")
        .into_iter()
        .next()
        .expect("a session");
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read")
        .expect("the session");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("run it");
    harness
        .session_store
        .add_session_event(&session_id, question("Which branch?"))
        .await
        .expect("the question");
    let item = loop {
        let frame = frames.next(Duration::from_secs(40)).await;
        log.line(format!("frame: {} {}", frame.event, frame.data));
        if let Some(item) = frame.data["entered"].as_array().and_then(|items| items.first()) {
            break item.as_str().expect("an item id").to_string();
        }
    };

    let claim = |claimant: &'static str| {
        client
            .post(url(&format!("/inbox/items/{item}/claim")))
            .json(&serde_json::json!({ "claimant": claimant }))
            .send()
    };
    let release = |claimant: &'static str| {
        client
            .delete(url(&format!("/inbox/items/{item}/claim")))
            .query(&[("claimant", claimant)])
            .send()
    };

    assert_eq!(
        claim("evaluation-scheduler:one").await.expect("claim").status(),
        200
    );
    claim_frame(&mut frames, &mut log, &item, "the claim").await;
    // A renewal moves the lease, which the stream reports as a claim change.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        claim("evaluation-scheduler:one").await.expect("renew").status(),
        200
    );
    claim_frame(&mut frames, &mut log, &item, "the renewal").await;
    assert_eq!(
        release("evaluation-scheduler:one").await.expect("release").status(),
        204
    );
    claim_frame(&mut frames, &mut log, &item, "the release").await;
}

/// The first `changed` frame naming `item`'s claim, for `reason: claim`,
/// within 10 s (the stream re-reads without a signal only after 30 s).
async fn claim_frame(frames: &mut Frames, log: &mut TestLog, item: &str, what: &str) {
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        let frame = frames.next(left).await;
        log.line(format!("{what}: {} {}", frame.event, frame.data));
        let names_item = frame.data["claims"]
            .as_array()
            .is_some_and(|claims| claims.iter().any(|claimed| claimed == item));
        if frame.event == "changed" && names_item {
            assert!(
                frame.data["reasons"].as_array().expect("reasons").iter().any(|r| r == "claim"),
                "{what}: the frame says why: {}",
                frame.data
            );
            return;
        }
    }
}

/// A feedback request's tags changed through `PATCH …/tags` (AFB-REQ8) wake
/// the inbox stream at once: a `changed` frame for `rank` (an item's content
/// changed), naming no entry or exit, well within the stream's 30 s re-read
/// without a signal, on both the task route and the session route. A change
/// that changes nothing sends no frame.
///
/// Fails if the tags route does not signal the inbox feed, if the feed does
/// not compare tags, or if a no-op change wakes readers (the negative
/// control).
///
/// @spec specs/Agent-Feedback.md#tags
/// @spec specs/REST-Service/API.md#inbox-stream
#[tokio::test]
async fn a_tag_change_wakes_the_inbox_stream_with_a_rank_frame() {
    let mut log = TestLog::new("a_tag_change_wakes_the_inbox_stream");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{}/api/v1{path}", harness.rest_url);
    let rest = ah_rest_client::RestClient::from_url(
        &harness.rest_url,
        ah_rest_client::AuthConfig::default(),
    )
    .expect("client");
    let task = rest
        .create_task(&RestHarness::sample_task_request())
        .await
        .expect("create a task");
    let session = task.session_ids.first().cloned().expect("a session");

    let mut frames = Frames::new(client.get(url("/inbox/events")).send().await.expect("stream"));
    assert_eq!(frames.next(Duration::from_secs(10)).await.event, "resync");

    let created: Value = client
        .post(url(&format!("/tasks/{}/feedback", task.task_id)))
        .json(&serde_json::json!({
            "type": "question",
            "question": "Which BIOS profile?",
            "sessionId": session,
            "tags": ["bios"],
        }))
        .send()
        .await
        .expect("raise")
        .json()
        .await
        .expect("the request");
    let request = created["id"].as_str().expect("request id").to_string();
    log.line(format!(
        "task {} session {session} request {request}",
        task.task_id
    ));
    // Its item enters the inbox.
    loop {
        let frame = frames.next(Duration::from_secs(40)).await;
        log.line(format!("entry: {} {}", frame.event, frame.data));
        if frame.data["entered"].as_array().is_some_and(|items| !items.is_empty()) {
            break;
        }
    }

    for (what, path) in [
        (
            "task route",
            format!("/tasks/{}/feedback/{request}/tags", task.task_id),
        ),
        (
            "session route",
            format!("/sessions/{session}/feedback/{request}/tags"),
        ),
    ] {
        let tag = format!("retag-{}", what.replace(' ', "-"));
        let status = client
            .patch(url(&path))
            .json(&serde_json::json!({ "add": [tag] }))
            .send()
            .await
            .expect("retag")
            .status();
        assert_eq!(status, 200, "{what}");
        let until = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let left = until.saturating_duration_since(tokio::time::Instant::now());
            let frame = frames.next(left).await;
            log.line(format!("{what}: {} {}", frame.event, frame.data));
            if frame.event != "changed" {
                continue;
            }
            let reasons = frame.data["reasons"].as_array().cloned().unwrap_or_default();
            if reasons.iter().any(|reason| reason == "rank") {
                let empty = |key: &str| frame.data[key].as_array().is_none_or(Vec::is_empty);
                assert!(
                    empty("entered") && empty("left"),
                    "{what}: a retag moves nothing in or out: {}",
                    frame.data
                );
                break;
            }
        }
    }

    // Negative control: removing a tag the request does not carry changes
    // nothing, and wakes no reader.
    let status = client
        .patch(url(&format!(
            "/tasks/{}/feedback/{request}/tags",
            task.task_id
        )))
        .json(&serde_json::json!({ "remove": ["absent"] }))
        .send()
        .await
        .expect("no-op")
        .status();
    assert_eq!(status, 200);
    let quiet = frames.try_next(Duration::from_secs(3)).await;
    log.line(format!("after the no-op: {quiet:?}"));
    assert!(
        quiet.as_ref().is_none_or(|frame| frame.event != "changed"),
        "a change that changed nothing sends no frame: {quiet:?}"
    );
}
