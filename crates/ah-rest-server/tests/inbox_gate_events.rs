// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A sudo or egress request a launcher's broker parked travels as an
//! `approval_required` session event and is listed as a `security_approval`
//! item (`specs/Sandboxing/Sudo-Broker.md` § Approval transport;
//! `specs/Inbox-Prioritization.md` § Inbox Items).
//!
//! - **A gate, not an approval request.** An `approval_required` event of
//!   category `sudo` (request `sudo:<id>`, summary the command) makes
//!   `GET /api/v1/inbox` list a `security_approval` item with
//!   `security {gate: "sudo", requestId: <id>, summary}`, and no
//!   `approval_request`; category `egress` gives `gate: "egress"`.
//! - **Beside the session's own wait.** A session that also waits on a
//!   question keeps that item too.
//! - **Decided, it leaves.** A `session_activity_observation` named
//!   `ah.gate.decided` for the request takes the item out.
//!
//! The server is single-user and keeps a recordings directory, as a
//! workstation's daemon does, so the inbox is read from the sessions' stored
//! wait state.
//!
//! # Mocks
//!
//! None but the task controller: a real server over real HTTP on a real
//! SQLite database; the broker's park and decision are appended to the
//! session's events, as a recorder's events arrive.

use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{
    SessionAgentQuestionKind, SessionDeliverer, SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::Value;

struct Server {
    harness: RestHarness,
    _recordings: tempfile::TempDir,
    key: String,
    client: reqwest::Client,
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now")
}

impl Server {
    async fn start() -> Self {
        let key = format!("gate-events-{}", uuid::Uuid::new_v4().simple());
        let recordings = tempfile::tempdir().expect("recordings dir");
        let config = ServerConfig {
            recordings_dir: Some(recordings.path().to_path_buf()),
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(key.clone()),
            jwt_secret: Some(format!(
                "gate-events-secret-{}",
                uuid::Uuid::new_v4().simple()
            )),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        Self {
            harness,
            _recordings: recordings,
            key,
            client: reqwest::Client::new(),
        }
    }

    async fn running_session(&self) -> String {
        let store = &self.harness.session_store;
        let id = store
            .create_session(&RestHarness::sample_task_request())
            .await
            .expect("create a session")
            .into_iter()
            .next()
            .expect("a session");
        let mut session = store.get_session(&id).await.expect("read").expect("the session");
        session.session.status = SessionStatus::Running;
        store.update_session(&id, &session).await.expect("run it");
        id
    }

    async fn append(&self, session_id: &str, event: SessionEvent) {
        self.harness
            .session_store
            .add_session_event(session_id, event)
            .await
            .expect("append");
    }
}

fn kinds_of(items: &[Value], session_id: &str) -> Vec<String> {
    items
        .iter()
        .filter(|item| item["session"]["id"] == session_id)
        .map(|item| item["kind"].as_str().unwrap_or_default().to_string())
        .collect()
}

impl Server {
    async fn inbox_items(&self) -> Vec<Value> {
        let response = self
            .client
            .get(format!("{}/api/v1/inbox", self.harness.rest_url))
            .header("authorization", format!("ApiKey {}", self.key))
            .send()
            .await
            .expect("inbox");
        assert_eq!(response.status(), StatusCode::OK);
        let inbox: Value = response.json().await.expect("JSON");
        inbox["items"].as_array().expect("items").clone()
    }

    async fn items_until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let items = self.inbox_items().await;
            if done(&items) {
                return items;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the inbox {what}: {items:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn a_parked_sudo_request_event_is_a_security_approval_item_until_decided() {
    let server = Server::start().await;
    let session = server.running_session().await;
    // The session also waits on a question of its own.
    server
        .append(
            &session,
            SessionEvent::agent_question(
                "q-1",
                SessionAgentQuestionKind::FreeForm,
                "Which branch?",
                &[],
                now_ms(),
            ),
        )
        .await;
    server
        .append(
            &session,
            SessionEvent::approval_required("sudo:7", "sudo", "systemctl restart docker", now_ms()),
        )
        .await;

    let items = server
        .items_until("lists the gate", |items| {
            kinds_of(items, &session).contains(&"security_approval".to_string())
        })
        .await;
    let gate = items
        .iter()
        .find(|item| {
            item["session"]["id"] == session.as_str() && item["kind"] == "security_approval"
        })
        .expect("the gate");
    assert_eq!(
        gate["security"],
        serde_json::json!({ "gate": "sudo", "requestId": 7, "summary": "systemctl restart docker" })
    );
    assert_eq!(gate["requestId"], "7");
    let kinds = kinds_of(&items, &session);
    assert!(
        kinds.contains(&"blocked_question".to_string()),
        "its own wait stays: {kinds:?}"
    );
    assert!(
        !kinds.contains(&"approval_request".to_string()),
        "a gate, not an approval request: {kinds:?}"
    );

    server
        .append(
            &session,
            SessionEvent::session_activity_observation(
                "ah.gate.decided",
                r#"{"request":"sudo:7","outcome":"approved"}"#,
                now_ms(),
            ),
        )
        .await;
    let items = server
        .items_until("drops the decided gate", |items| {
            !kinds_of(items, &session).contains(&"security_approval".to_string())
        })
        .await;
    assert!(
        kinds_of(&items, &session).contains(&"blocked_question".to_string()),
        "its own wait stays"
    );
}

#[tokio::test]
async fn a_parked_egress_request_event_is_an_egress_gate() {
    let server = Server::start().await;
    let session = server.running_session().await;
    server
        .append(
            &session,
            SessionEvent::approval_required(
                "egress:3",
                "egress",
                "registry.npmjs.org:443",
                now_ms(),
            ),
        )
        .await;
    let items = server
        .items_until("lists the gate", |items| {
            kinds_of(items, &session).contains(&"security_approval".to_string())
        })
        .await;
    let gate = items.iter().find(|item| item["kind"] == "security_approval").expect("the gate");
    assert_eq!(gate["security"]["gate"], "egress");
    assert_eq!(gate["security"]["requestId"], 3);
    assert_eq!(gate["security"]["summary"], "registry.npmjs.org:443");
}

fn gate_ids(items: &[Value], session_id: &str) -> Vec<String> {
    items
        .iter()
        .filter(|item| item["session"]["id"] == session_id && item["kind"] == "security_approval")
        .map(|item| item["id"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// A `session_resumed` within the launcher's execution (an answered
/// question) leaves its broker's request listed; a stop takes it out with no
/// decision (`specs/Sandboxing/Sudo-Broker.md` § Approval transport, "A
/// request lives as long as its launcher").
#[tokio::test]
async fn a_request_outlives_a_resume_within_the_execution_but_not_a_stop() {
    let server = Server::start().await;
    let session = server.running_session().await;
    server
        .append(
            &session,
            SessionEvent::approval_required("sudo:4", "sudo", "apt-get install jq", now_ms()),
        )
        .await;
    let listed = gate_ids(
        &server
            .items_until("lists the gate", |items| {
                !gate_ids(items, &session).is_empty()
            })
            .await,
        &session,
    );
    server
        .append(
            &session,
            SessionEvent::session_resumed(SessionDeliverer::Human, now_ms()),
        )
        .await;
    // A later park shows the resume was read before it.
    server
        .append(
            &session,
            SessionEvent::approval_required("egress:5", "egress", "deb.debian.org:443", now_ms()),
        )
        .await;
    let items = server
        .items_until("lists the later gate", |items| {
            gate_ids(items, &session).len() == 2
        })
        .await;
    let ids = gate_ids(&items, &session);
    assert!(
        ids.contains(&listed[0]),
        "the first gate keeps its item: {ids:?}"
    );
    assert_ne!(ids[0], ids[1], "each gate has its own item id");

    let store = &server.harness.session_store;
    let mut stored = store.get_session(&session).await.expect("read").expect("the session");
    stored.session.status = SessionStatus::Stopped;
    store.update_session(&session, &stored).await.expect("stop it");
    server
        .append(
            &session,
            SessionEvent::status(SessionStatus::Stopped, now_ms()),
        )
        .await;
    server
        .items_until("drops the stopped session's gates", |items| {
            gate_ids(items, &session).is_empty()
        })
        .await;
}

/// The next `text/event-stream` frame of `stream` that `wanted` accepts.
async fn frame_where(
    stream: &mut reqwest::Response,
    buffer: &mut String,
    what: &str,
    wanted: impl Fn(&Value) -> bool,
) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            while let Some(end) = buffer.find("\n\n") {
                let block = buffer[..end].to_string();
                buffer.drain(..end + 2);
                let data = block
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim)
                    .collect::<String>();
                if let Ok(frame) = serde_json::from_str::<Value>(&data) {
                    if wanted(&frame) {
                        return frame;
                    }
                }
            }
            let chunk = stream.chunk().await.expect("bytes").expect("the stream stays open");
            buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} in time"))
}

/// A park and a decision wake the inbox stream: it names the gate's item as
/// entered, then as left (`specs/REST-Service/API.md`, `security_approval`).
#[tokio::test]
async fn a_park_and_a_decision_wake_the_inbox_stream() {
    let server = Server::start().await;
    let session = server.running_session().await;
    // The inbox is read once first, so the session's fold is kept live.
    server.inbox_items().await;
    let mut stream = server
        .client
        .get(format!("{}/api/v1/inbox/events", server.harness.rest_url))
        .header("authorization", format!("ApiKey {}", server.key))
        .send()
        .await
        .expect("stream");
    assert!(stream.status().is_success());
    let mut buffer = String::new();
    // The stream's first read is its `resync`: park only after it, so the
    // gate is a change and not part of the first view.
    frame_where(&mut stream, &mut buffer, "the resync", |frame| {
        frame["reason"].is_string()
    })
    .await;

    server
        .append(
            &session,
            SessionEvent::approval_required("sudo:9", "sudo", "mount /dev/sdb1", now_ms()),
        )
        .await;
    let entered = frame_where(
        &mut stream,
        &mut buffer,
        "a frame naming an entered item",
        |frame| frame["entered"].as_array().is_some_and(|ids| !ids.is_empty()),
    )
    .await;
    let item = entered["entered"][0].as_str().expect("an item id").to_string();
    assert!(
        item.starts_with(&format!("{session}@")),
        "the gate's item: {item}"
    );
    assert_eq!(
        gate_ids(&server.inbox_items().await, &session),
        vec![item.clone()]
    );

    server
        .append(
            &session,
            SessionEvent::session_activity_observation(
                "ah.gate.decided",
                r#"{"request":"sudo:9","outcome":"denied"}"#,
                now_ms(),
            ),
        )
        .await;
    let left = frame_where(
        &mut stream,
        &mut buffer,
        "a frame naming a left item",
        |frame| frame["left"].as_array().is_some_and(|ids| !ids.is_empty()),
    )
    .await;
    assert_eq!(
        left["left"][0],
        item.as_str(),
        "the decided gate's item leaves"
    );
}
