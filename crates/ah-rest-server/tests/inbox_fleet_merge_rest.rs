// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon's `GET /api/v1/inbox` merges its connected servers' inboxes
//! (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
//! daemon"; DAPP-AREQ3, the desktop app shows the hub's inbox as its own).
//!
//! Two real REST servers, each over its own real database: a hub holding
//! waiting sessions, and a daemon holding one of its own. Sessions are driven
//! by pushing the events a recorder reports through each server's session
//! store. The daemon reads the hub over real HTTP with the real REST client.
//!
//! One stand-in, justified: the daemon's connection to the hub is a small
//! `FleetUpstream` that holds a `RestClient` for the hub's URL, in place of
//! the workstation runtime's connection pool (`ah_server`'s
//! `UpstreamBroker`). The pool is built from an enrolled `[servers.<name>]`
//! catalog with its credential and reverse stream, none of which this merge
//! reads: what is under test is the merge in the daemon's REST server, and
//! the request it makes is the same `GET /api/v1/inbox` through the same
//! `RestClient::get_inbox`. `crates/ah-cli/tests/fleet_webui_m15.rs` covers
//! the pool against a real hub process.

mod common;

use std::io::Write as _;
use std::sync::Arc;

use ah_domain_types::{AgentSoftware, SessionPriority};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, FleetServer, InboxResponse,
    SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::fleet_upstream::{FleetSession, FleetUpstream, FleetUpstreamError};
use ah_rest_server::models::SessionStore as _;
use async_trait::async_trait;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use reqwest::{Client, StatusCode};
use serde_json::Value;

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-inbox-fleet-merge-rest-{name}-{}.log",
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

/// The daemon's connection to one server, `name` at `url` (see the module
/// docs for why this stands in for the connection pool), with the daemon's
/// index of that server's sessions: the ids in `indexed`, which the pool's
/// lifecycle sync keeps in the real daemon.
struct OneServer {
    name: String,
    url: String,
    indexed: Vec<String>,
}

#[async_trait]
impl FleetUpstream for OneServer {
    fn servers(&self) -> Vec<FleetServer> {
        vec![FleetServer {
            name: self.name.clone(),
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
                server: self.name.clone(),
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

    async fn inbox(&self, server: &str) -> Result<InboxResponse, FleetUpstreamError> {
        let client = ah_rest_client::RestClient::from_url(&self.url, Default::default()).map_err(
            |error| FleetUpstreamError::Unavailable {
                server: server.to_string(),
                detail: error.to_string(),
            },
        )?;
        client.get_inbox().await.map_err(|error| FleetUpstreamError::Unavailable {
            server: server.to_string(),
            detail: error.to_string(),
        })
    }

    // The rest of what a daemon reads of a connected server's inbox items
    // (the scheduler's reads, FM25), over the same `RestClient`; this file's
    // tests do not run a scheduler.

    async fn session_history(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<Vec<SessionEvent>, FleetUpstreamError> {
        self.client(server)?
            .get_session_history_events(session_id, None)
            .await
            .map_err(|error| unavailable(server, error))
    }

    async fn claim_item(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<ah_rest_api_contract::InboxClaimOutcome, FleetUpstreamError> {
        self.client(server)?
            .claim_inbox_item(item_id, claimant)
            .await
            .map_err(|error| unavailable(server, error))
    }

    async fn release_item_claim(
        &self,
        server: &str,
        item_id: &str,
        claimant: &str,
    ) -> Result<(), FleetUpstreamError> {
        self.client(server)?
            .release_inbox_item_claim(item_id, claimant)
            .await
            .map_err(|error| unavailable(server, error))
    }
}

impl OneServer {
    fn client(&self, server: &str) -> Result<ah_rest_client::RestClient, FleetUpstreamError> {
        ah_rest_client::RestClient::from_url(&self.url, Default::default())
            .map_err(|error| unavailable(server, error))
    }
}

fn unavailable(server: &str, error: impl std::fmt::Display) -> FleetUpstreamError {
    FleetUpstreamError::Unavailable {
        server: server.to_string(),
        detail: error.to_string(),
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

/// A Claude Code session on `harness` at `priority`, parked `ago_ms` ago.
async fn waiting(harness: &RestHarness, priority: SessionPriority, ago_ms: u64) -> String {
    let mut request = RestHarness::sample_task_request();
    request.agents[0].agent.software = AgentSoftware::Claude;
    request.priority = Some(priority);
    let session_id = harness
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).expect("time");
    harness
        .session_store
        .add_session_event(
            &session_id,
            SessionEvent::session_awaiting_input("stop-hook", now - ago_ms),
        )
        .await
        .expect("park the session");
    session_id
}

async fn inbox(http: &Client, url: &str, log: &mut TestLog) -> Value {
    let response = http.get(format!("{url}/api/v1/inbox")).send().await.expect("GET /api/v1/inbox");
    assert_eq!(response.status(), StatusCode::OK, "the inbox is served");
    let inbox: Value = response.json().await.expect("JSON");
    log.record(format!("inbox: {inbox}"));
    inbox
}

/// `(server, session id)` of each item, in the served order.
fn order(inbox: &Value) -> Vec<(Option<String>, String)> {
    inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["server"].as_str().map(str::to_string),
                item["session"]["id"].as_str().expect("session id").to_string(),
            )
        })
        .collect()
}

/// The daemon serves its own item and the hub's, tagged with the hub's name,
/// in the merged order (the hub's urgent item first, then the daemon's high
/// one, then the hub's normal ones in the hub's order), renumbered. With the
/// hub gone, the daemon's own item is still served and the hub is listed as
/// degraded rather than its items silently disappearing. A filtered read is
/// the daemon's own.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_daemon_inbox_merges_the_hub_inbox() {
    let mut log = TestLog::new("merge");
    let http = Client::new();

    let hub = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config()).await;
    let hub_urgent = waiting(&hub, SessionPriority::Urgent, 60_000).await;
    let hub_old = waiting(&hub, SessionPriority::Normal, 7_200_000).await;
    let hub_new = waiting(&hub, SessionPriority::Normal, 3_600_000).await;

    let daemon_config = config();
    let slot = daemon_config.fleet_upstream.clone();
    let daemon =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), daemon_config).await;
    let local_high = waiting(&daemon, SessionPriority::High, 120_000).await;

    // Before any fleet is connected the daemon serves its own inbox.
    let alone = inbox(&http, &daemon.rest_url, &mut log).await;
    assert_eq!(order(&alone), [(None, local_high.clone())]);

    slot.install(Arc::new(OneServer {
        name: "hub".to_string(),
        url: hub.rest_url.clone(),
        indexed: vec![hub_urgent.clone(), hub_old.clone(), hub_new.clone()],
    }));
    let merged = inbox(&http, &daemon.rest_url, &mut log).await;
    let hub_name = Some("hub".to_string());
    assert_eq!(
        order(&merged),
        [
            (hub_name.clone(), hub_urgent),
            (None, local_high.clone()),
            (hub_name.clone(), hub_old),
            (hub_name.clone(), hub_new),
        ],
        "log: {}",
        log.path.display()
    );
    let positions: Vec<u64> = merged["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["position"].as_u64().expect("position"))
        .collect();
    assert_eq!(positions, [1, 2, 3, 4]);
    assert!(merged.get("degraded").is_none(), "{merged}");

    // Each hub item carries the hub's base URL, under which a client opens
    // an item with no session (a note) without a session on the hub
    // (`specs/REST-Service/API.md` § Inbox, `serverOrigin`); the daemon's own
    // item carries neither field.
    let origins: Vec<(Option<&str>, Option<&str>)> = merged["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| (item["server"].as_str(), item["serverOrigin"].as_str()))
        .collect();
    let hub_origin = hub.rest_url.trim_end_matches('/');
    assert_eq!(
        origins,
        [
            (Some("hub"), Some(hub_origin)),
            (None, None),
            (Some("hub"), Some(hub_origin)),
            (Some("hub"), Some(hub_origin)),
        ],
        "{merged}"
    );

    // A read narrowed to an organization is the daemon's own.
    let scoped = http
        .get(format!("{}/api/v1/inbox?org_id=default", daemon.rest_url))
        .send()
        .await
        .expect("scoped GET")
        .json::<Value>()
        .await
        .expect("JSON");
    log.record(format!("scoped: {scoped}"));
    assert!(
        order(&scoped).iter().all(|(server, _)| server.is_none()),
        "{scoped}"
    );

    // The hub goes away: its items are left out and it is degraded.
    hub.shutdown();
    let without = inbox(&http, &daemon.rest_url, &mut log).await;
    assert_eq!(order(&without), [(None, local_high)]);
    let degraded = without["degraded"].as_array().expect("degraded");
    assert_eq!(degraded.len(), 1, "{without}");
    assert_eq!(degraded[0]["server"], "hub");
    assert!(degraded[0]["reason"].as_str().is_some_and(|reason| !reason.is_empty()));
}

/// The daemon serves only the fleet items it can open. The hub's inbox reads
/// the hub's own database, while the daemon opens a fleet session through its
/// index of the hub's sessions (`GET /api/v1/sessions/{id}`); a session the
/// hub registered that has not reached the index yet (a direct session of a
/// third machine, before the lifecycle feed carried registrations) is an item
/// whose page answers 404, and Next landed on "Task not found". It is left
/// out of the merge until the index lists it, then served.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_daemon_inbox_serves_no_fleet_item_it_cannot_open() {
    let mut log = TestLog::new("unindexed");
    let http = Client::new();

    let hub = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config()).await;
    let indexed = waiting(&hub, SessionPriority::Normal, 120_000).await;
    let unindexed = waiting(&hub, SessionPriority::Urgent, 60_000).await;

    let daemon_config = config();
    let slot = daemon_config.fleet_upstream.clone();
    let daemon =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), daemon_config).await;
    slot.install(Arc::new(OneServer {
        name: "hub".to_string(),
        url: hub.rest_url.clone(),
        indexed: vec![indexed.clone()],
    }));

    let status_of = |id: &str| {
        let url = format!("{}/api/v1/sessions/{id}", daemon.rest_url);
        let http = http.clone();
        async move { http.get(url).send().await.expect("GET session").status() }
    };
    // The precondition the fleet showed: the hub serves both, the daemon can
    // open only the indexed one.
    assert_eq!(status_of(&indexed).await, StatusCode::OK);
    assert_eq!(status_of(&unindexed).await, StatusCode::NOT_FOUND);

    let merged = inbox(&http, &daemon.rest_url, &mut log).await;
    let hub_name = Some("hub".to_string());
    assert_eq!(
        order(&merged),
        [(hub_name.clone(), indexed.clone())],
        "the daemon serves no item whose session it answers 404 for; log: {}",
        log.path.display()
    );
    assert_eq!(merged["items"][0]["position"], 1, "{merged}");
    assert!(
        merged.get("degraded").is_none(),
        "the hub was read: {merged}"
    );

    // Once the index lists it, the item is served and opens.
    slot.install(Arc::new(OneServer {
        name: "hub".to_string(),
        url: hub.rest_url.clone(),
        indexed: vec![indexed.clone(), unindexed.clone()],
    }));
    assert_eq!(status_of(&unindexed).await, StatusCode::OK);
    let later = inbox(&http, &daemon.rest_url, &mut log).await;
    assert_eq!(
        order(&later),
        [(hub_name.clone(), unindexed), (hub_name, indexed)],
        "log: {}",
        log.path.display()
    );
}

/// A server's own sessions are not repeated from the hub. A direct session
/// the daemon registered with the hub is listed by the hub too, under the
/// same item id; the daemon serves it once, as its own item (no `server`),
/// beside the hub's own items.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_daemon_inbox_serves_its_own_direct_session_once() {
    let mut log = TestLog::new("own-once");
    let http = Client::new();

    let hub = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config()).await;
    let hub_only = waiting(&hub, SessionPriority::Normal, 120_000).await;

    let daemon_config = config();
    let slot = daemon_config.fleet_upstream.clone();
    let daemon =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), daemon_config).await;
    let mut request = RestHarness::sample_task_request();
    request.agents[0].agent.software = AgentSoftware::Claude;
    let own = daemon
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    let parked_at = u64::try_from(chrono::Utc::now().timestamp_millis()).expect("time") - 60_000;
    let own_parked = SessionEvent::session_awaiting_input("stop-hook", parked_at);
    daemon
        .session_store
        .add_session_event(&own, own_parked.clone())
        .await
        .expect("park the session");

    // The daemon registered the session with the hub, whose recording
    // upload carried the same park.
    let registered = http
        .put(format!("{}/api/v1/sessions/{own}/direct", hub.rest_url))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            "daemon-device",
        )
        .json(&ah_rest_api_contract::DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            ..ah_rest_api_contract::DirectSessionRegistration::bare(SessionStatus::Running)
        })
        .send()
        .await
        .expect("PUT direct");
    assert!(registered.status().is_success(), "{}", registered.status());
    hub.session_store.add_session_event(&own, own_parked).await.expect("hub park");
    let hub_inbox = inbox(&http, &hub.rest_url, &mut log).await;
    let own_on_hub: Vec<String> = hub_inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["session"]["id"] == own.as_str())
        .map(|item| item["id"].as_str().expect("id").to_string())
        .collect();
    let own_local = inbox(&http, &daemon.rest_url, &mut log).await;
    assert_eq!(
        own_on_hub,
        [own_local["items"][0]["id"].as_str().expect("id").to_string()],
        "precondition: the hub lists the daemon's session under the daemon's item id; log: {}",
        log.path.display()
    );

    slot.install(Arc::new(OneServer {
        name: "hub".to_string(),
        url: hub.rest_url.clone(),
        indexed: vec![hub_only.clone(), own.clone()],
    }));
    let merged = inbox(&http, &daemon.rest_url, &mut log).await;
    assert_eq!(
        order(&merged),
        [(Some("hub".to_string()), hub_only), (None, own)],
        "the daemon's own session is served once, as its own; log: {}",
        log.path.display()
    );
}
