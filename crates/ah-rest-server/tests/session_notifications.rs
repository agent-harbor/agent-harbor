// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ANC-AREQ8: an operator's tool appends a pointer to a session's channel
//! without a turn (`specs/Agent-Notification-Channel.md` ANC-AREQ8;
//! `specs/REST-Service/API.md` § Append a Notification to a Session's
//! Channel).
//!
//! `POST /api/v1/sessions/{id}/notifications` against the production server
//! over a real SQLite file. The session's own monitor is played over its real
//! route (`POST /api/v1/session-queue/monitor` with the session's capability
//! token): its presence heartbeat, its held wait and its read, the same
//! requests `ah agent notifications` makes from inside a sandbox. One stand-in,
//! not under test: the live transport (`ScriptedAgent`), an agent process that
//! takes structured prompts or answers them ambiguously.
//!
//! @tag agent-notification-channel
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

use std::collections::HashMap;
use std::fs::{self, File, metadata};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_notification_routing::drain_endpoint::{DrainOp, DrainRequest, DrainResponse};
use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, NO_EVENT_SEEN, NotificationEvent, NotificationStore, Trust,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::{DefaultServerDependencies, TaskController},
    state::AppState,
};
use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::json;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-rest-session-notifications-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

/// A live agent that takes every structured prompt, or answers each one
/// ambiguously (`ambiguous`), as an agent that died mid-delivery does.
#[derive(Default)]
struct ScriptedAgent {
    ambiguous: bool,
    prompts: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl TaskController for ScriptedAgent {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.prompts
            .lock()
            .expect("prompt recorder")
            .push((session_id.to_string(), message.to_string()));
        if self.ambiguous {
            return Err(
                ah_core::structured_prompt::StructuredPromptDeliveryError::Ambiguous {
                    session_id: session_id.to_string(),
                    detail: "the agent stopped answering mid-delivery".to_string(),
                },
            );
        }
        Ok(())
    }
}

struct Harness {
    base_url: String,
    state: AppState,
    database: PathBuf,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Harness {
    async fn start(agent: Arc<dyn TaskController>) -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let database = temp.path().join("rest.sqlite");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: database.to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            enable_cors: true,
            ..ServerConfig::default()
        };
        let mut state = DefaultServerDependencies::new_read_only(config)
            .await
            .expect("dependencies")
            .into_state();
        state.task_controller = Some(agent);
        let mut server_config = state.config.clone();
        server_config.bind_addr = "127.0.0.1:0".parse().expect("addr");
        let server = Server::with_state(server_config, state.clone()).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            bound.serve().await.expect("server should run");
        });
        let harness = Self {
            base_url,
            state,
            database,
            handle,
            _temp: temp,
        };
        harness.wait_for_health().await;
        harness
    }

    async fn wait_for_health(&self) {
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(response) =
                client.get(format!("{}/api/v1/healthz", self.base_url)).send().await
            {
                if response.status().is_success() {
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server did not become healthy"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A task with one live session, created over HTTP, and the session's
    /// capability token.
    async fn live_session(&self) -> (String, String) {
        let workspace = self._temp.path().join(format!("workspace-{}", Uuid::new_v4()));
        fs::create_dir_all(&workspace).expect("workspace");
        let client = RestClient::from_url(&self.base_url, AuthConfig::default()).expect("client");
        let task = client.create_task(&task_request(&workspace)).await.expect("create task");
        let session_id = task.session_ids.first().cloned().expect("session id");
        let mut internal = self
            .state
            .session_store
            .get_session(&session_id)
            .await
            .expect("read session")
            .expect("session exists");
        internal.session.status = SessionStatus::Running;
        self.state
            .session_store
            .update_session(&session_id, &internal)
            .await
            .expect("mark live");
        let token = self
            .state
            .sdk_tokens
            .mint_session_capability_token(&session_id, &[])
            .expect("mint the session's capability token");
        (session_id, token)
    }

    /// The session's queue, read the way `ah agent notifications` reads it:
    /// a separate connection to the same file, admitting nothing.
    async fn queue_of(&self, session_id: &str) -> Vec<NotificationEvent> {
        let store = NotificationStore::open_at_url(&format!("sqlite:{}", self.database.display()))
            .await
            .expect("open the notification store");
        AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new())
            .read_from(
                TenantContext::default().org_id().as_str(),
                session_id,
                NO_EVENT_SEEN,
            )
            .await
            .expect("read the queue")
    }

    /// `POST /api/v1/sessions/{target}/notifications` with `body`, with the
    /// operator's credential, or `session_token` when given.
    async fn notify(
        &self,
        target: &str,
        session_token: Option<&str>,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let mut request = reqwest::Client::new()
            .post(format!(
                "{}/api/v1/sessions/{target}/notifications",
                self.base_url
            ))
            .json(&body);
        if let Some(token) = session_token {
            request = request.header("authorization", format!("AhSessionToken {token}"));
        }
        let response = request.send().await.expect("notify");
        let status = response.status();
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    /// `POST /api/v1/sessions/{target}/prompt` as the operator.
    async fn prompt(&self, target: &str, text: &str) -> (StatusCode, serde_json::Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/sessions/{target}/prompt", self.base_url))
            .json(&json!({"prompt": text}))
            .send()
            .await
            .expect("prompt");
        let status = response.status();
        let body = response.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    /// One request of the session's own monitor, over its real route.
    async fn monitor(&self, token: &str, request: &DrainRequest) -> DrainResponse {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/session-queue/monitor", self.base_url))
            .header("authorization", format!("AhSessionToken {token}"))
            .json(request)
            .send()
            .await
            .expect("monitor request");
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.expect("a drain response")
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

fn task_request(workspace: &Path) -> CreateTaskRequest {
    CreateTaskRequest {
        priority: None,
        origin_front_end: None,
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "agent notification channel ANC-AREQ8".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn answered(question: &str) -> serde_json::Value {
    json!({
        "kind": "fleet_ask.answered",
        "summary": format!("The operator answered {question}"),
        "follow_up": format!("fleet-ask show {question}"),
        "payload": {"question": question, "answer": "go ahead"},
        "source": "fleet-ask",
    })
}

/// The session's own monitor is attached and waiting. The notification
/// answers 201 with `reader_present: true`, ends the held wait at once, and
/// the monitor's next read carries one line with the request's exact kind,
/// summary and follow-up, `trust: external` and `source:
/// operator_tool:fleet-ask`. The payload is echoed, never streamed. A second
/// session with no monitor answers `reader_present: false`.
#[tokio::test]
async fn an_operator_tool_notification_wakes_the_sessions_own_monitor_with_its_exact_line() {
    let mut log = TestLog::new("wakes-monitor");
    let harness = Harness::start(Arc::new(ScriptedAgent::default())).await;
    let (session, token) = harness.live_session().await;

    // The monitor attaches: a heartbeat, then a wait that learns the
    // current version.
    let heartbeat = harness
        .monitor(&token, &DrainRequest::monitor(DrainOp::Heartbeat, Some(0)))
        .await;
    log.record(format!("heartbeat: {heartbeat:?}"));
    assert_eq!(heartbeat, DrainResponse::Acknowledged);
    let DrainResponse::Waited { version, .. } = harness
        .monitor(&token, &DrainRequest::wait(0, 0, Duration::from_millis(1)))
        .await
    else {
        panic!("a monitor's wait is answered `waited`");
    };

    // The held wait, as `ah agent notifications` holds it.
    let wait = {
        let base_url = harness.base_url.clone();
        let token = token.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let response: DrainResponse = reqwest::Client::new()
                .post(format!("{base_url}/api/v1/session-queue/monitor"))
                .header("authorization", format!("AhSessionToken {token}"))
                .json(&DrainRequest::wait(0, version, Duration::from_secs(8)))
                .send()
                .await
                .expect("held wait")
                .json()
                .await
                .expect("a drain response");
            (response, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (status, body) = harness.notify(&session, None, answered("q-1")).await;
    log.record(format!("notify: {status} {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["session_id"], session);
    assert_eq!(body["kind"], "fleet_ask.answered");
    assert_eq!(body["reader_present"], true, "{body}");
    assert_eq!(body["replayed"], false);
    assert_eq!(
        body["payload"],
        json!({"question": "q-1", "answer": "go ahead"})
    );
    let event_id = body["event_id"].as_u64().expect("event_id");

    let (woken, waited) = wait.await.expect("wait task");
    log.record(format!("woken after {waited:?}: {woken:?}"));
    assert!(
        matches!(woken, DrainResponse::Waited { changed: true, .. }),
        "the append ends the held wait: {woken:?}"
    );
    assert!(
        waited < Duration::from_secs(5),
        "the wait ended on the append, not on its bound: {waited:?}"
    );

    let DrainResponse::MonitorEvents { events, .. } =
        harness.monitor(&token, &DrainRequest::monitor(DrainOp::Read, Some(0))).await
    else {
        panic!("a monitor's read is answered with its events");
    };
    log.record(format!("read: {events:#?}"));
    assert_eq!(events.len(), 1, "one line: {events:#?}");
    let line = serde_json::to_value(&events[0]).expect("the line as JSON");
    assert_eq!(line["id"].as_u64(), Some(event_id));
    assert_eq!(line["kind"], "fleet_ask.answered");
    assert_eq!(line["summary"], "The operator answered q-1");
    assert_eq!(line["follow_up"], "fleet-ask show q-1");
    assert_eq!(line["trust"], "external");
    assert_eq!(line["source"], "operator_tool:fleet-ask");
    assert!(
        line.get("payload").is_none(),
        "the payload is never streamed: {line}"
    );

    // Negative control: a session with no monitor attached.
    let (other, _) = harness.live_session().await;
    let (status, body) = harness.notify(&other, None, answered("q-2")).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["reader_present"], false, "{body}");

    harness.stop().await;
}

/// A session whose last prompt was delivered ambiguously holds later prompts
/// behind that operation (409). The notification route does not wait on that
/// lock: it answers 201, appends one event, and sends nothing to the agent.
/// The session has no workspace snapshot.
#[tokio::test]
async fn an_operator_tool_notification_reaches_a_session_whose_prompt_delivery_is_uncertain() {
    let mut log = TestLog::new("uncertain-delivery");
    let agent = Arc::new(ScriptedAgent {
        ambiguous: true,
        ..ScriptedAgent::default()
    });
    let harness = Harness::start(agent.clone()).await;
    let (session, _token) = harness.live_session().await;

    let (status, body) = harness.prompt(&session, "first prompt").await;
    log.record(format!("first prompt: {status} {body}"));
    assert_eq!(body["stopReason"], "delivery_uncertain", "{status} {body}");
    let (status, body) = harness.prompt(&session, "second prompt").await;
    log.record(format!("second prompt: {status} {body}"));
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the prompt route holds later prompts behind the uncertain one: {body}"
    );
    let sent_before = agent.prompts.lock().expect("prompts").len();

    let (status, body) = harness.notify(&session, None, answered("q-3")).await;
    log.record(format!("notify: {status} {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let queue = harness.queue_of(&session).await;
    assert_eq!(queue.len(), 1, "{queue:#?}");
    assert_eq!(queue[0].kind.as_str(), "fleet_ask.answered");
    assert_eq!(queue[0].trust, Trust::External);
    assert_eq!(
        agent.prompts.lock().expect("prompts").len(),
        sent_before,
        "a notification is not a turn: nothing is sent to the agent"
    );

    harness.stop().await;
}

/// The route's refusals, each appending nothing: an unknown session (404), an
/// empty kind or summary (400), a kind outside the three (422
/// `not_admitted`), and an agent's own credential (403).
#[tokio::test]
async fn the_notification_route_refuses_unknown_sessions_bad_fields_unadmitted_kinds_and_agent_tokens()
 {
    let mut log = TestLog::new("refusals");
    let harness = Harness::start(Arc::new(ScriptedAgent::default())).await;
    let (session, token) = harness.live_session().await;

    let (status, body) = harness.notify("no-such-session", None, answered("q-4")).await;
    log.record(format!("unknown: {status} {body}"));
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let mut empty_kind = answered("q-4");
    empty_kind["kind"] = json!("");
    let (status, body) = harness.notify(&session, None, empty_kind).await;
    log.record(format!("empty kind: {status} {body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let mut empty_summary = answered("q-4");
    empty_summary["summary"] = json!(" \n ");
    let (status, body) = harness.notify(&session, None, empty_summary).await;
    log.record(format!("empty summary: {status} {body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let mut unadmitted = answered("q-4");
    unadmitted["kind"] = json!("session.finished");
    let (status, body) = harness.notify(&session, None, unadmitted).await;
    log.record(format!("unadmitted: {status} {body}"));
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("not_admitted"), "{body}");

    let (status, body) = harness.notify(&session, Some(&token), answered("q-4")).await;
    log.record(format!("session token: {status} {body}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    assert!(
        harness.queue_of(&session).await.is_empty(),
        "no refused request appended anything"
    );

    // Vacuity guard: the same session accepts a well-formed request.
    let (status, body) = harness.notify(&session, None, answered("q-4")).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(harness.queue_of(&session).await.len(), 1);

    harness.stop().await;
}

/// A second request with the same idempotency key answers 200 with the first
/// event's id and appends nothing; another key appends a second event.
#[tokio::test]
async fn a_repeated_idempotency_key_answers_the_first_event_and_appends_nothing() {
    let mut log = TestLog::new("idempotency");
    let harness = Harness::start(Arc::new(ScriptedAgent::default())).await;
    let (session, _token) = harness.live_session().await;

    let mut request = answered("q-5");
    request["idempotency_key"] = json!("q-5:answer:1");
    let (status, first) = harness.notify(&session, None, request.clone()).await;
    log.record(format!("first: {status} {first}"));
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["replayed"], false);

    let (status, again) = harness.notify(&session, None, request).await;
    log.record(format!("again: {status} {again}"));
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["replayed"], true);
    assert_eq!(again["event_id"], first["event_id"]);
    let queue = harness.queue_of(&session).await;
    assert_eq!(queue.len(), 1, "{queue:#?}");
    assert_eq!(
        queue[0].correlation_id.as_deref(),
        Some("notify:q-5:answer:1")
    );

    let mut other = answered("q-5");
    other["idempotency_key"] = json!("q-5:answer:2");
    let (status, body) = harness.notify(&session, None, other).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_ne!(body["event_id"], first["event_id"]);
    assert_eq!(harness.queue_of(&session).await.len(), 2);

    harness.stop().await;
}
