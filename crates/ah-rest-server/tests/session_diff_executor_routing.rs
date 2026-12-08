// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15 integration tests for the session-diff executor-routing path.
//!
//! Covers two entries from
//! `milestones/Executor-Enrollment.plan.org §M15.Verification`:
//!
//! 1. `session_diff_routes_to_executor_when_executor_resident`
//! 2. `session_diff_returns_503_when_executor_lost`
//!
//! Both share the same harness: a fresh REST server is wired up with
//! the M15 dependencies (`ExecutorPresenceRegistry`,
//! `StaticExecutorRouter`) populated to claim that the test session is
//! executor-resident. The "executor side" is a stub
//! [`ExecutorPullClient`] that returns a known fixture; one test
//! verifies the diff round-trips, the other forces the presence FSM to
//! `Lost` before the GET and asserts the structured 503 body.
//!
//! The tests deliberately do NOT bring up real QUIC. M15's protocol
//! work is exercised end-to-end by `ah_executor_control_proto`'s unit
//! tests (which use `tokio::io::duplex`) and by the in-daemon
//! dispatcher tests in `ah-cli`. The job of THIS test file is to prove
//! that the REST handler consults the router + presence registry and
//! issues the right RPC over whatever transport it's given.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{collections::HashMap, net::SocketAddr};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_executor_control_proto::{
    PullRpcError, PullRpcRequest, PullRpcResponse, SessionDiffPathPayload, SessionDiffPayload,
    SessionFilePayload, SessionLogEntry, SessionLogsPayload,
};
use ah_local_db::test_insert_minimal_session_row;
use ah_rest_api_contract::{
    LogEntry, RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::{
    Server, ServerConfig,
    dependencies::DefaultServerDependencies,
    executor_presence::PresenceConfig,
    executor_routing::{
        ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
    },
    models::InternalSession,
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::Utc;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Mutex;

// =============================================================================
// Stub pull-RPC client
// =============================================================================

/// In-memory pull-RPC client. Tracks the methods the REST handler
/// invoked so the assertions can prove the dispatch happened, and
/// returns a fixed `SessionDiffPayload` from the M15 fixture.
struct StubPullClient {
    diff: SessionDiffPayload,
    logs: SessionLogsPayload,
    transport_error: Option<String>,
    calls: Mutex<Vec<String>>,
    session_ids: Mutex<Vec<String>>,
}

impl StubPullClient {
    fn new(diff: SessionDiffPayload) -> Self {
        let logs = fixture_logs(&diff.session_id);
        Self {
            diff,
            logs,
            transport_error: None,
            calls: Mutex::new(Vec::new()),
            session_ids: Mutex::new(Vec::new()),
        }
    }

    fn transport_error(diff: SessionDiffPayload, message: impl Into<String>) -> Self {
        let logs = fixture_logs(&diff.session_id);
        Self {
            diff,
            logs,
            transport_error: Some(message.into()),
            calls: Mutex::new(Vec::new()),
            session_ids: Mutex::new(Vec::new()),
        }
    }

    async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }

    async fn session_ids(&self) -> Vec<String> {
        self.session_ids.lock().await.clone()
    }
}

#[async_trait]
impl ExecutorPullClient for StubPullClient {
    async fn call(&self, request: PullRpcRequest) -> Result<PullRpcResponse, PullClientError> {
        self.calls.lock().await.push(request.method_name().to_string());
        if let Some(message) = self.transport_error.as_ref() {
            return Err(PullClientError::Transport(message.clone()));
        }
        match request {
            PullRpcRequest::GetSessionDiff { session_id } => {
                self.session_ids.lock().await.push(session_id);
                Ok(PullRpcResponse::SessionDiff(self.diff.clone()))
            }
            PullRpcRequest::GetSessionDiffPath { session_id, path } => {
                self.session_ids.lock().await.push(session_id.clone());
                Ok(PullRpcResponse::SessionDiffPath(SessionDiffPathPayload {
                    session_id,
                    path,
                    diff: self.diff.diff.clone(),
                }))
            }
            PullRpcRequest::ReadSessionFile { session_id, path } => {
                self.session_ids.lock().await.push(session_id.clone());
                Ok(PullRpcResponse::SessionFile(SessionFilePayload {
                    session_id,
                    path,
                    snapshot_id: "git-worktree".to_string(),
                    content_type: "text/plain; charset=utf-8".to_string(),
                    size_bytes: 6,
                    bytes_b64: "aGVsbG8K".to_string(),
                }))
            }
            PullRpcRequest::GetSessionLogs { session_id, .. } => {
                self.session_ids.lock().await.push(session_id);
                Ok(PullRpcResponse::SessionLogs(self.logs.clone()))
            }
            _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                "stub: only session inspection methods are wired",
            ))),
        }
    }
}

// =============================================================================
// Harness
// =============================================================================

struct Harness {
    base_url: String,
    pull_client: Arc<StubPullClient>,
    presence: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
    router: Arc<StaticExecutorRouter>,
}

fn ephemeral_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    addr
}

async fn spawn_server(session_id: &str, executor_id: &str, diff: SessionDiffPayload) -> Harness {
    spawn_server_with_pull_client(session_id, executor_id, Arc::new(StubPullClient::new(diff)))
        .await
}

async fn spawn_server_with_pull_client(
    session_id: &str,
    executor_id: &str,
    pull_client: Arc<StubPullClient>,
) -> Harness {
    spawn_server_with_route(session_id, session_id, executor_id, pull_client).await
}

async fn spawn_server_with_route(
    route_session_id: &str,
    executor_session_id: &str,
    executor_id: &str,
    pull_client: Arc<StubPullClient>,
) -> Harness {
    let addr = ephemeral_addr();
    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();

    // M15 wiring: swap the presence registry for one with tight timing,
    // and install a StaticExecutorRouter pointing the test session at
    // the stub pull client.
    let presence = Arc::new(
        ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
            PresenceConfig::tight_for_tests(),
        ),
    );
    state.executor_presence = presence.clone();

    let pull_client_dyn: Arc<dyn ExecutorPullClient> = pull_client.clone();
    let router = Arc::new(StaticExecutorRouter::new());
    router
        .set_executor_route_alias(
            route_session_id,
            executor_session_id,
            executor_id,
            pull_client_dyn,
        )
        .await;
    state.executor_session_router = Some(router.clone() as Arc<dyn ExecutorSessionRouter>);

    // Register the executor in the presence registry as Available.
    presence.register(executor_id, executor_id, Instant::now()).await;

    // Seed the session row so the REST handler's
    // `require_tenant_session` gate passes.
    test_insert_minimal_session_row(
        state.db.pool(),
        route_session_id,
        "00000000-0000-0000-0000-000000000000",
    )
    .await
    .expect("seed session row");

    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = server.run().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });

    wait_for_health(&base_url).await;
    Harness {
        base_url,
        pull_client,
        presence,
        router,
    }
}

struct UnroutedHarness {
    base_url: String,
}

async fn spawn_server_with_unrouted_vm_session(session_id: &str) -> UnroutedHarness {
    spawn_server_with_unrouted_workspace_provider(session_id, "vm").await
}

async fn spawn_server_with_unrouted_workspace_provider(
    session_id: &str,
    workspace_provider: &str,
) -> UnroutedHarness {
    let addr = ephemeral_addr();
    let config = ServerConfig {
        bind_addr: addr,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();

    insert_vm_session(&state, session_id, workspace_provider).await;

    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = server.run().await;
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });

    wait_for_health(&base_url).await;
    UnroutedHarness { base_url }
}

async fn insert_vm_session(
    state: &ah_rest_server::state::AppState,
    session_id: &str,
    workspace_provider: &str,
) {
    let now = Utc::now();
    let session = Session {
        cost: None,
        id: session_id.to_string(),
        org_id: Some("00000000-0000-0000-0000-000000000000".to_string()),
        project_id: Some("ah-local-default".to_string()),
        task: TaskInfo {
            prompt: "vm session diff routing regression".to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.5".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: workspace_provider.to_string(),
            snapshot_preference: Vec::new(),
            mount_path: "/home/agent/agent-harbor".to_string(),
            host: Some("ah-agent-test".to_string()),
            devcontainer_details: None,

            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        status: SessionStatus::Running,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        started_at: Some(now),
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{session_id}"),
            events: format!("/api/v1/sessions/{session_id}/events"),
            logs: format!("/api/v1/sessions/{session_id}/logs"),
        },
        priority: Default::default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    };
    state
        .session_store
        .insert_session(
            InternalSession {
                created_from_request: false,
                extensions_request: None,
                manager_request: None,
                provisioned_workspace_cleanup: None,
                session,
                logs: Vec::<LogEntry>::new(),
                events: Vec::<SessionEvent>::new(),
                observed_timeline: None,
                output: None,
                fleet_assignment: None,
                completion_criteria: None,
            },
            None,
            None,
        )
        .await
        .expect("insert VM session");
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn fixture_diff(session_id: &str) -> SessionDiffPayload {
    SessionDiffPayload {
        session_id: session_id.to_string(),
        from_snapshot_id: "snap-base".into(),
        to_snapshot_id: "snap-head".into(),
        diff: "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n".into(),
        stat: " x | 1 +-".into(),
        files_changed: 1,
        lines_added: 1,
        lines_removed: 1,
        files: vec![json!({
            "path": "x",
            "status": "modified",
            "linesAdded": 1,
            "linesRemoved": 1,
            "binary": false,
        })],
    }
}

fn fixture_logs(session_id: &str) -> SessionLogsPayload {
    SessionLogsPayload {
        session_id: session_id.to_string(),
        entries: vec![
            fixture_log_record(
                1,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "first remote executor log".to_string(),
                    None,
                    1_700_000_000_000,
                ),
            ),
            fixture_log_record(
                2,
                SessionEvent::status(SessionStatus::Running, 1_700_000_000_250),
            ),
            fixture_log_record(
                3,
                SessionEvent::log(
                    SessionLogLevel::Warn,
                    "newest remote executor log".to_string(),
                    None,
                    1_700_000_000_500,
                ),
            ),
        ],
        next_since: Some(3),
    }
}

fn fixture_log_record(event_idx: u64, event: SessionEvent) -> SessionLogEntry {
    let timestamp_us = event.timestamp() * 1_000;
    let payload = serde_json::to_vec(&event).expect("encode fixture SessionEvent");
    SessionLogEntry {
        event_idx,
        timestamp_us,
        kind: "agent_event_tag_fixture".to_string(),
        payload_b64: B64.encode(payload),
    }
}

// =============================================================================
// 1. session_diff_routes_to_executor_when_executor_resident
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn session_diff_routes_to_executor_when_executor_resident() {
    let session_id = "sess-routed";
    let executor_id = "exec-routed";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff.clone()).await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.expect("decode json body");
    // Top-level shape: SessionDiffResponse — `diff`, `from`, `to`,
    // `files_changed`, etc.
    assert_eq!(body["diff"], diff.diff, "diff body must round-trip");
    assert_eq!(body["from"]["id"], diff.from_snapshot_id);
    assert_eq!(body["to"]["id"], diff.to_snapshot_id);
    assert_eq!(body["filesChanged"], diff.files_changed);
    assert_eq!(body["linesAdded"], diff.lines_added);
    assert_eq!(body["linesRemoved"], diff.lines_removed);
    assert_eq!(body["subject"]["id"], session_id);

    // And the REST handler issued exactly one GetSessionDiff RPC.
    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec!["get_session_diff".to_string()],
        "exactly one GetSessionDiff RPC must have been issued"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_files_routes_to_executor_when_executor_resident() {
    let session_id = "sess-files-routed";
    let executor_id = "exec-files-routed";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff).await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/files", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /files");
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.expect("decode json body");
    assert_eq!(body["total"], 1);
    assert_eq!(body["baseSnapshot"]["id"], "snap-base");
    assert_eq!(body["snapshot"]["id"], "snap-head");
    assert_eq!(body["items"][0]["path"], "x");
    assert_eq!(body["items"][0]["status"], "modified");
    assert_eq!(body["items"][0]["linesAdded"], 1);
    assert_eq!(body["items"][0]["linesRemoved"], 1);
    assert_eq!(body["items"][0]["sessionId"], session_id);

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec!["get_session_diff".to_string()],
        "GET /files should dispatch exactly one GetSessionDiff RPC"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_logs_routes_to_executor_when_executor_resident() {
    let session_id = "sess-logs-routed";
    let executor_id = "exec-logs-routed";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff).await;

    let client = Client::new();
    let url = format!(
        "{}/api/v1/sessions/{}/logs?tail=1",
        harness.base_url, session_id
    );
    let response = client.get(&url).send().await.expect("send GET /logs");
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.expect("decode json body");
    assert_eq!(body["items"].as_array().expect("items array").len(), 1);
    assert_eq!(body["items"][0]["level"], "warn");
    assert_eq!(
        body["items"][0]["message"], "newest remote executor log",
        "GET /logs must decode executor AHR session events before applying tail"
    );

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec!["get_session_logs".to_string()],
        "GET /logs should dispatch exactly one GetSessionLogs RPC"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_session_forgets_executor_route() {
    let session_id = "sess-stop-forgets-route";
    let executor_id = "exec-stop-forgets-route";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff).await;

    assert!(
        harness.router.route_session(session_id).await.is_some(),
        "test setup must begin with a routed executor session"
    );

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/stop", harness.base_url, session_id);
    let response = client.post(&url).send().await.expect("send POST /stop");
    assert_eq!(response.status(), StatusCode::OK);

    assert!(
        harness.router.route_session(session_id).await.is_none(),
        "stopping a routed executor session must reap the stale route"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_file_metadata_routes_to_executor_when_executor_resident() {
    let session_id = "sess-file-metadata-routed";
    let executor_id = "exec-file-metadata-routed";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff).await;

    let client = Client::new();
    let url = format!(
        "{}/api/v1/sessions/{}/files/x",
        harness.base_url, session_id
    );
    let response = client.get(&url).send().await.expect("send GET /files/x");
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.expect("decode json body");
    assert_eq!(body["path"], "x");
    assert_eq!(body["status"], "modified");
    assert_eq!(body["linesAdded"], 1);
    assert_eq!(body["linesRemoved"], 1);
    assert_eq!(body["sessionId"], session_id);
    assert_eq!(body["baseSnapshot"]["id"], "snap-base");
    assert_eq!(body["snapshot"]["id"], "snap-head");

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec!["get_session_diff".to_string()],
        "GET /files/{{path}} should dispatch exactly one GetSessionDiff RPC"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_file_diff_routes_to_executor_when_executor_resident() {
    let session_id = "sess-file-diff-routed";
    let executor_id = "exec-file-diff-routed";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff.clone()).await;

    let client = Client::new();
    let url = format!(
        "{}/api/v1/sessions/{}/diff/x?context=5",
        harness.base_url, session_id
    );
    let response = client.get(&url).send().await.expect("send GET /diff/x");
    assert_eq!(response.status(), StatusCode::OK);

    let body: Value = response.json().await.expect("decode json body");
    assert_eq!(body["path"], "x");
    assert_eq!(body["status"], "modified");
    assert_eq!(body["diff"], diff.diff);
    assert_eq!(body["linesAdded"], 1);
    assert_eq!(body["linesRemoved"], 1);
    assert_eq!(body["contextLines"], 5);
    assert_eq!(body["sessionId"], session_id);
    assert_eq!(body["baseSnapshot"]["id"], "snap-base");
    assert_eq!(body["snapshot"]["id"], "snap-head");

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec![
            "get_session_diff".to_string(),
            "get_session_diff_path".to_string()
        ],
        "GET /diff/{{path}} should dispatch aggregate metadata and path-scoped diff RPCs"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_file_content_routes_to_executor_when_executor_resident() {
    let session_id = "sess-file-content-routed";
    let executor_id = "exec-file-content-routed";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff).await;

    let client = Client::new();
    let url = format!(
        "{}/api/v1/sessions/{}/files/content/x",
        harness.base_url, session_id
    );
    let response = client.get(&url).send().await.expect("send GET /files/content/x");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("x-ah-session-id").and_then(|value| value.to_str().ok()),
        Some(session_id)
    );
    assert_eq!(
        response.headers().get("x-ah-snapshot-id").and_then(|value| value.to_str().ok()),
        Some("git-worktree")
    );
    assert_eq!(
        response.headers().get("x-ah-file-path").and_then(|value| value.to_str().ok()),
        Some("x")
    );

    let body = response.bytes().await.expect("read body");
    assert_eq!(body.as_ref(), b"hello\n");

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec![
            "get_session_diff".to_string(),
            "read_session_file".to_string()
        ],
        "GET /files/content/{{path}} should verify diff membership before reading remote content"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn parent_session_alias_forwards_canonical_executor_session_id() {
    let parent_session_id = "sess-parent-recording";
    let child_session_id = "vm-session-child-executor";
    let executor_id = "exec-parent-alias";
    let diff = fixture_diff(child_session_id);
    let pull_client = Arc::new(StubPullClient::new(diff.clone()));
    let harness = spawn_server_with_route(
        parent_session_id,
        child_session_id,
        executor_id,
        pull_client,
    )
    .await;

    let client = Client::new();

    let diff_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/diff",
            harness.base_url, parent_session_id
        ))
        .send()
        .await
        .expect("send parent GET /diff");
    assert_eq!(diff_response.status(), StatusCode::OK);
    let diff_body: Value = diff_response.json().await.expect("decode diff");
    assert_eq!(
        diff_body["subject"]["id"], parent_session_id,
        "REST response must remain keyed by the parent session URL id"
    );
    assert_eq!(diff_body["diff"], diff.diff);

    let files_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/files",
            harness.base_url, parent_session_id
        ))
        .send()
        .await
        .expect("send parent GET /files");
    assert_eq!(files_response.status(), StatusCode::OK);
    let files_body: Value = files_response.json().await.expect("decode files");
    assert_eq!(files_body["items"][0]["sessionId"], parent_session_id);

    let metadata_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/files/x",
            harness.base_url, parent_session_id
        ))
        .send()
        .await
        .expect("send parent GET /files/x");
    assert_eq!(metadata_response.status(), StatusCode::OK);
    let metadata_body: Value = metadata_response.json().await.expect("decode metadata");
    assert_eq!(metadata_body["sessionId"], parent_session_id);

    let file_diff_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/diff/x",
            harness.base_url, parent_session_id
        ))
        .send()
        .await
        .expect("send parent GET /diff/x");
    assert_eq!(file_diff_response.status(), StatusCode::OK);
    let file_diff_body: Value = file_diff_response.json().await.expect("decode file diff");
    assert_eq!(file_diff_body["sessionId"], parent_session_id);

    let content_response = client
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/x",
            harness.base_url, parent_session_id
        ))
        .send()
        .await
        .expect("send parent GET /files/content/x");
    assert_eq!(content_response.status(), StatusCode::OK);
    assert_eq!(
        content_response
            .headers()
            .get("x-ah-session-id")
            .and_then(|value| value.to_str().ok()),
        Some(parent_session_id),
        "REST response headers must remain keyed by the parent session URL id"
    );

    let session_ids = harness.pull_client.session_ids().await;
    assert_eq!(
        session_ids,
        vec![
            child_session_id.to_string(),
            child_session_id.to_string(),
            child_session_id.to_string(),
            child_session_id.to_string(),
            child_session_id.to_string(),
            child_session_id.to_string(),
            child_session_id.to_string(),
        ],
        "all pull-RPCs for the parent route alias must use the child executor session id"
    );
}

// =============================================================================
// 2. session_diff_returns_503_when_executor_lost
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn session_diff_returns_503_when_executor_lost() {
    let session_id = "sess-lost";
    let executor_id = "exec-lost";
    let diff = fixture_diff(session_id);
    let harness = spawn_server(session_id, executor_id, diff).await;

    // Push the executor through Available → Degraded → Lost by
    // ticking with timestamps past the lost threshold.
    let cfg = *harness.presence.cfg();
    let t0 = Instant::now();
    // First tick: Available → Degraded.
    let _ = harness
        .presence
        .tick_all(t0 + cfg.degraded_after + Duration::from_millis(50))
        .await;
    // Second tick: Degraded → Lost.
    let _ = harness.presence.tick_all(t0 + cfg.lost_after + Duration::from_millis(50)).await;

    let snap = harness.presence.snapshot(executor_id).await.expect("snapshot");
    assert_eq!(
        snap.state.presence,
        ah_rest_server::executor_presence::ExecutorPresence::Lost,
        "executor must be Lost before the GET"
    );

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["code"], "executor_unreachable");
    assert_eq!(body["executor"], executor_id);
    assert_eq!(body["presence"], "lost");

    // And no RPC was issued for the Lost path.
    let calls = harness.pull_client.calls().await;
    assert!(
        calls.is_empty(),
        "no pull-RPCs may be issued when the executor is Lost; got {calls:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_diff_returns_503_when_executor_transport_drops() {
    let session_id = "sess-transport-drop-diff";
    let executor_id = "exec-transport-drop-diff";
    let diff = fixture_diff(session_id);
    let pull_client = Arc::new(StubPullClient::transport_error(diff, "connection lost"));
    let harness = spawn_server_with_pull_client(session_id, executor_id, pull_client).await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["title"], "Service Unavailable");
    let detail = body["detail"].as_str().expect("detail");
    assert!(
        detail.contains("transport failure") && detail.contains("connection lost"),
        "unexpected body: {body}"
    );

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec!["get_session_diff".to_string()],
        "transport drop must happen after exactly one attempted pull-RPC"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_files_returns_503_when_executor_transport_drops() {
    let session_id = "sess-transport-drop-files";
    let executor_id = "exec-transport-drop-files";
    let diff = fixture_diff(session_id);
    let pull_client = Arc::new(StubPullClient::transport_error(diff, "connection lost"));
    let harness = spawn_server_with_pull_client(session_id, executor_id, pull_client).await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/files", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /files");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["title"], "Service Unavailable");
    let detail = body["detail"].as_str().expect("detail");
    assert!(
        detail.contains("transport failure") && detail.contains("connection lost"),
        "unexpected body: {body}"
    );

    let calls = harness.pull_client.calls().await;
    assert_eq!(
        calls,
        vec!["get_session_diff".to_string()],
        "GET /files should dispatch exactly one GetSessionDiff RPC before transport failure"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_diff_returns_503_for_unrouted_vm_workspace() {
    let session_id = "sess-unrouted-vm-diff";
    let harness = spawn_server_with_unrouted_vm_session(session_id).await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["title"], "Service Unavailable");
    assert!(
        body["detail"]
            .as_str()
            .expect("detail")
            .contains("without a live executor route"),
        "unexpected body: {body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_diff_returns_503_for_unrouted_remote_vm_workspace() {
    let session_id = "sess-unrouted-remote-vm-diff";
    let harness = spawn_server_with_unrouted_workspace_provider(session_id, "remote-vm").await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/diff", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /diff");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["title"], "Service Unavailable");
    assert!(
        body["detail"]
            .as_str()
            .expect("detail")
            .contains("without a live executor route"),
        "unexpected body: {body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_files_returns_503_for_unrouted_vm_workspace() {
    let session_id = "sess-unrouted-vm-files";
    let harness = spawn_server_with_unrouted_vm_session(session_id).await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/files", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /files");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["title"], "Service Unavailable");
    assert!(
        body["detail"]
            .as_str()
            .expect("detail")
            .contains("without a live executor route"),
        "unexpected body: {body}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_files_returns_503_for_unrouted_remote_vm_workspace() {
    let session_id = "sess-unrouted-remote-vm-files";
    let harness = spawn_server_with_unrouted_workspace_provider(session_id, "remote-vm").await;

    let client = Client::new();
    let url = format!("{}/api/v1/sessions/{}/files", harness.base_url, session_id);
    let response = client.get(&url).send().await.expect("send GET /files");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body: Value = response.json().await.expect("decode 503 body");
    assert_eq!(body["title"], "Service Unavailable");
    assert!(
        body["detail"]
            .as_str()
            .expect("detail")
            .contains("without a live executor route"),
        "unexpected body: {body}"
    );
}
