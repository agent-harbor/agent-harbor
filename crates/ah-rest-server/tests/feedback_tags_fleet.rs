// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A question's tags through a daemon's merged inbox (`specs/Agent-Feedback.md`
//! § Tags; `specs/Inbox-Prioritization.md` § "A fleet's inbox through the
//! local daemon", "Acting on an item"):
//!
//! - a tags change the daemon gets for a connected server's item is forwarded
//!   to that server, which applies it (`ah inbox tag` on a fleet item);
//! - a connected server's tags are shown cleaned: what a tag may not hold (a
//!   terminal escape, a bidirectional override) is removed, whatever the
//!   server sent.
//!
//! Two real REST servers, each over its own real database: a hub holding a
//! session that raised a tagged question, and a daemon. One stand-in,
//! justified as in `inbox_fleet_merge_rest.rs`: the daemon's connection to
//! the hub is a small `FleetUpstream` over a real `RestClient` for the hub's
//! URL, in place of the workstation runtime's connection pool, which this
//! does not exercise. It can also rewrite the tags of the hub's inbox items,
//! standing for an older hub that did not refuse them.

mod common;

use std::io::Write as _;
use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, FeedbackTagsChange,
    FeedbackTagsResponse, FleetServer, InboxResponse, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::fleet_upstream::{FleetSession, FleetUpstream, FleetUpstreamError};
use async_trait::async_trait;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-feedback-tags-fleet-{name}-{}.log",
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

/// The daemon's connection to the hub (see the module docs), with the
/// daemon's index of the hub's sessions, and the tags an older hub would send
/// in place of each item's own (`None`: the hub's own).
struct Hub {
    url: String,
    indexed: Vec<String>,
    sent_tags: Mutex<Option<Vec<String>>>,
    /// Every tags change forwarded, as `(session, request)`.
    forwarded: Mutex<Vec<(String, String)>>,
}

const HUB: &str = "hub";

impl Hub {
    fn client(&self) -> Result<ah_rest_client::RestClient, FleetUpstreamError> {
        ah_rest_client::RestClient::from_url(&self.url, Default::default()).map_err(|error| {
            FleetUpstreamError::Unavailable {
                server: HUB.to_string(),
                detail: error.to_string(),
            }
        })
    }
}

fn unavailable(error: impl std::fmt::Display) -> FleetUpstreamError {
    FleetUpstreamError::Unavailable {
        server: HUB.to_string(),
        detail: error.to_string(),
    }
}

/// The hub's refusal relayed with its status, as the daemon's connection pool
/// relays it (`ah_server`'s `upstream_error`); anything else is a transport
/// failure.
fn relayed(error: ah_rest_client::RestClientError) -> FleetUpstreamError {
    match error {
        ah_rest_client::RestClientError::ServerError { status, details } => {
            FleetUpstreamError::Refused {
                server: HUB.to_string(),
                status: status.as_u16(),
                problem: details,
            }
        }
        other => unavailable(other),
    }
}

#[async_trait]
impl FleetUpstream for Hub {
    fn servers(&self) -> Vec<FleetServer> {
        vec![FleetServer {
            name: HUB.to_string(),
            url: self.url.clone(),
            state: "online".to_string(),
        }]
    }

    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    fn sessions(&self) -> Vec<FleetSession> {
        self.indexed
            .iter()
            .map(|session_id| FleetSession {
                server: HUB.to_string(),
                session_id: session_id.clone(),
                executor: None,
                status: SessionStatus::Running,
                agent: Some("claude".to_string()),
                repo: None,
                created_at: None,
                updated_at: None,
                ended_at: None,
                origin_front_end: Default::default(),
                host: None,
                title: None,
                description: None,
                handle: None,
                branch: None,
                withheld: Vec::new(),
            })
            .collect()
    }

    async fn create_task(
        &self,
        server: &str,
        _request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError> {
        Err(FleetUpstreamError::UnknownServer(server.to_string()))
    }

    async fn inbox(&self, _server: &str) -> Result<InboxResponse, FleetUpstreamError> {
        let mut inbox = self.client()?.get_inbox().await.map_err(unavailable)?;
        let sent = self.sent_tags.lock().expect("sent tags").clone();
        if let Some(sent) = sent {
            for item in &mut inbox.items {
                item.tags.clone_from(&sent);
            }
        }
        Ok(inbox)
    }

    async fn set_question_tags(
        &self,
        _server: &str,
        session_id: &str,
        request_id: &str,
        change: &FeedbackTagsChange,
    ) -> Result<FeedbackTagsResponse, FleetUpstreamError> {
        self.forwarded
            .lock()
            .expect("forwarded")
            .push((session_id.to_string(), request_id.to_string()));
        let mut answer = self
            .client()?
            .set_session_feedback_tags(session_id, request_id, change)
            .await
            .map_err(relayed)?;
        let sent = self.sent_tags.lock().expect("sent tags").clone();
        if let Some(sent) = sent {
            answer.tags = sent;
        }
        Ok(answer)
    }
}

fn config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

/// A hub with one session that raised a question tagged `bios`, and a daemon
/// connected to it: `(hub, daemon, hub's connection, task, session, request)`.
async fn fleet() -> (RestHarness, RestHarness, Arc<Hub>, String, String, String) {
    let hub = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config()).await;
    let rest = ah_rest_client::RestClient::from_url(&hub.rest_url, Default::default())
        .expect("hub client");
    let task = rest
        .create_task(&RestHarness::sample_task_request())
        .await
        .expect("create a hub task");
    let session = task.session_ids.first().cloned().expect("a session");
    let created: Value = Client::new()
        .post(format!(
            "{}/api/v1/tasks/{}/feedback",
            hub.rest_url, task.task_id
        ))
        .json(&json!({
            "type": "question",
            "question": "Which BIOS profile?",
            "sessionId": session,
            "tags": ["bios"],
        }))
        .send()
        .await
        .expect("raise on the hub")
        .json()
        .await
        .expect("the request");
    let request = created["id"].as_str().expect("request id").to_string();

    let daemon_config = config();
    let slot = daemon_config.fleet_upstream.clone();
    let daemon =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), daemon_config).await;
    let connection = Arc::new(Hub {
        url: hub.rest_url.clone(),
        indexed: vec![session.clone()],
        sent_tags: Mutex::new(None),
        forwarded: Mutex::new(Vec::new()),
    });
    slot.install(connection.clone());
    (hub, daemon, connection, task.task_id, session, request)
}

/// The hub item of `session` in the daemon's merged inbox.
async fn merged_item(daemon: &RestHarness, session: &str, log: &mut TestLog) -> Value {
    let inbox: Value = Client::new()
        .get(format!("{}/api/v1/inbox", daemon.rest_url))
        .send()
        .await
        .expect("GET the daemon's inbox")
        .json()
        .await
        .expect("JSON");
    log.record(format!("daemon inbox: {inbox}"));
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["session"]["id"] == session && item["server"] == HUB)
        .cloned()
        .unwrap_or_else(|| panic!("the hub's item of {session} in {inbox}"))
}

/// `ah inbox tag` on a fleet item: the daemon's session route forwards the
/// change to the hub, which applies it; the hub's own read then carries it.
/// Fails if the daemon answers the change itself (it holds no such request:
/// `404`) or forwards a session of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_tags_change_on_a_fleet_item_is_applied_by_its_server() {
    let mut log = TestLog::new("forward");
    let (hub, daemon, connection, task, session, request) = fleet().await;
    let item = merged_item(&daemon, &session, &mut log).await;
    assert_eq!(item["tags"], json!(["bios"]), "{item}");
    assert_eq!(item["requestId"], json!(request), "{item}");

    let response = Client::new()
        .patch(format!(
            "{}/api/v1/sessions/{session}/feedback/{request}/tags",
            daemon.rest_url
        ))
        .json(&json!({ "add": ["release-gate"] }))
        .send()
        .await
        .expect("PATCH the daemon");
    let status = response.status();
    let body: Value = response.json().await.expect("JSON");
    log.record(format!("daemon PATCH: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tags"], json!(["bios", "release-gate"]), "{body}");
    assert_eq!(
        *connection.forwarded.lock().expect("forwarded"),
        vec![(session.clone(), request.clone())]
    );

    // The hub holds the change.
    let on_hub: Value = Client::new()
        .get(format!(
            "{}/api/v1/tasks/{task}/feedback/{request}",
            hub.rest_url
        ))
        .send()
        .await
        .expect("GET on the hub")
        .json()
        .await
        .expect("JSON");
    log.record(format!("hub request: {on_hub}"));
    assert_eq!(on_hub["tags"], json!(["bios", "release-gate"]), "{on_hub}");

    // The hub's refusal is relayed, not turned into the daemon's own.
    let refused = Client::new()
        .patch(format!(
            "{}/api/v1/sessions/{session}/feedback/{request}/tags",
            daemon.rest_url
        ))
        .json(&json!({ "add": ["bi\u{202E}os"] }))
        .send()
        .await
        .expect("PATCH the daemon");
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(connection.forwarded.lock().expect("forwarded").len(), 2);

    // Negative control: a session neither the daemon nor its index knows.
    let unknown = Client::new()
        .patch(format!(
            "{}/api/v1/sessions/no-such-session/feedback/{request}/tags",
            daemon.rest_url
        ))
        .json(&json!({ "add": ["x"] }))
        .send()
        .await
        .expect("PATCH the daemon");
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(connection.forwarded.lock().expect("forwarded").len(), 2);
}

/// An older or untrusted hub's tags reach neither the daemon's inbox readers
/// nor a forwarded change's answer raw: a terminal escape, a bidirectional
/// override and a line separator are removed, an emptied tag dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_connected_servers_tags_are_shown_cleaned() {
    let mut log = TestLog::new("sanitize");
    let (_hub, daemon, connection, _task, session, request) = fleet().await;
    *connection.sent_tags.lock().expect("sent tags") = Some(vec![
        "\u{1b}]0;owned\u{7}title".to_string(),
        "bi\u{202E}os".to_string(),
        "a\u{2028}b".to_string(),
        "\u{200B}".to_string(),
    ]);
    let item = merged_item(&daemon, &session, &mut log).await;
    assert_eq!(
        item["tags"],
        json!(["]0;ownedtitle", "bios", "ab"]),
        "{item}"
    );

    let response = Client::new()
        .patch(format!(
            "{}/api/v1/sessions/{session}/feedback/{request}/tags",
            daemon.rest_url
        ))
        .json(&json!({ "add": ["fine"] }))
        .send()
        .await
        .expect("PATCH the daemon");
    let body: Value = response.json().await.expect("JSON");
    log.record(format!("daemon PATCH: {body}"));
    assert_eq!(
        body["tags"],
        json!(["]0;ownedtitle", "bios", "ab"]),
        "{body}"
    );
}
