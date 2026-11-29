// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DAPP-AREQ3 item 3 (`specs/Agent-Harbor-GUI.md`) and
//! `specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
//! daemon", "Acting on an item": the desktop app's inbox lists the hub's
//! items, and changing one's priority goes to its server. Before this relay
//! the daemon answered the WebUI's `PATCH /api/v1/sessions/{id}` of a hub
//! session with 404 "Session Not Found" (seen live on m1, 2026-11-06).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies`)
//! serves the request through its real router. The one stand-in is the
//! [`FleetUpstream`] the daemon runtime installs: the real one
//! (`ah_server::fleet_tasks::UpstreamBroker`) relays with the one-line
//! `RestClient::update_session_priority` call over the daemon's pooled
//! connection, which needs a running hub; the plan's live check covers it.
//!
//! Run: `just test-rust-package-focused ah-rest-server session_priority_fleet_relay`

use std::sync::{Arc, Mutex};

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, FleetServer, ProblemDetails, Session,
    SessionStatus,
};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    fleet_upstream::{FleetSession, FleetUpstream, FleetUpstreamError},
    handlers::fleet_sessions::session_from_fleet,
};
use async_trait::async_trait;
use serde_json::{Value, json};

const HUB_SESSION: &str = "hub-session-1";
const REFUSED_SESSION: &str = "hub-session-refused";

/// One hub holding two sessions; it records each priority change it is
/// asked for and refuses any for `REFUSED_SESSION`.
#[derive(Default)]
struct OneHub {
    changes: Mutex<Vec<(String, String, SessionPriority)>>,
}

fn entry(session_id: &str) -> FleetSession {
    FleetSession {
        server: "hub".to_string(),
        session_id: session_id.to_string(),
        executor: Some("exec-1".to_string()),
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
        vec![entry(HUB_SESSION), entry(REFUSED_SESSION)]
    }

    async fn update_session_priority(
        &self,
        server: &str,
        session_id: &str,
        priority: SessionPriority,
    ) -> Result<Session, FleetUpstreamError> {
        if session_id == REFUSED_SESSION {
            return Err(FleetUpstreamError::Refused {
                server: server.to_string(),
                status: 409,
                problem: Box::new(ProblemDetails {
                    problem_type: "about:blank".to_string(),
                    title: "Conflict".to_string(),
                    status: Some(409),
                    detail: "no session record".to_string(),
                    errors: Default::default(),
                }),
            });
        }
        self.changes
            .lock()
            .unwrap()
            .push((server.to_string(), session_id.to_string(), priority));
        let mut session = session_from_fleet(&entry(session_id));
        // The hub's own view: no origin labels (the daemon adds them).
        session.task.labels.clear();
        session.priority = priority;
        Ok(session)
    }
}

async fn patch(upstream: Arc<OneHub>, session_id: &str, body: Value) -> (u16, Value) {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    config.fleet_upstream.install(upstream);
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let response = reqwest::Client::new()
        .patch(format!("{base}/api/v1/sessions/{session_id}"))
        .json(&body)
        .send()
        .await
        .expect("request");
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    handle.abort();
    (status, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_sessions_priority_change_goes_to_its_server() {
    let hub = Arc::new(OneHub::default());
    let (status, body) = patch(hub.clone(), HUB_SESSION, json!({ "priority": "high" })).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(
        *hub.changes.lock().unwrap(),
        [(
            "hub".to_string(),
            HUB_SESSION.to_string(),
            SessionPriority::High
        )]
    );
    // The hub's answer, with the origin the daemon's list and page show.
    assert_eq!(body["id"], HUB_SESSION, "{body}");
    assert_eq!(body["priority"], "high", "{body}");
    assert_eq!(
        body["task"]["labels"]["agentHarbor.server"], "hub",
        "{body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_body_for_a_hub_session_is_refused_without_asking_the_hub() {
    let hub = Arc::new(OneHub::default());
    let (status, body) = patch(hub.clone(), HUB_SESSION, json!({ "priority": "urgentest" })).await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = patch(hub.clone(), HUB_SESSION, json!({})).await;
    assert_eq!(status, 400, "{body}");
    assert!(hub.changes.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hubs_refusal_is_relayed() {
    let hub = Arc::new(OneHub::default());
    let (status, body) = patch(hub, REFUSED_SESSION, json!({ "priority": "low" })).await;
    assert_eq!(status, 409, "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_no_one_holds_is_still_not_found() {
    let hub = Arc::new(OneHub::default());
    let (status, body) = patch(hub.clone(), "nobody-has-it", json!({ "priority": "low" })).await;
    assert_eq!(status, 404, "{body}");
    assert!(hub.changes.lock().unwrap().is_empty());
}
