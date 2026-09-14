// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3 thin-client test: assert `ah agent start --sandbox vm` POSTs to
//! the daemon's `POST /api/v1/vm-sessions/launch` endpoint with the
//! right payload.
//!
//! Covers the `cli_thin_client_posts_to_rest_endpoint` entry from
//! `specs/Public/Legacy-Retirement-Integration.plan.org §LR3`.
//!
//! The test stands up an in-process mock REST server that mirrors the
//! LR3 endpoint's shape (it accepts a `VmSessionLaunchRequest`, records
//! the body, returns a synthetic `ready` response). It then invokes
//! `vm_provisioning::launch_vm_session_via_rest` directly — that's the
//! same helper `start.rs::run_vm_task` calls once daemon discovery
//! resolves — and asserts the payload + the response decoding.

#![allow(clippy::disallowed_methods)]

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use ah_cli::agent::vm_provisioning::{VmSessionLaunchRestRequest, launch_vm_session_via_rest};
use ah_rest_api_contract::{
    StartingPointBuildMetadata, StartingPointBuildStatus, StartingPointSelection,
};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Router, response::IntoResponse};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;

// ---------------------------------------------------------------------------
// Mock REST server mirroring `POST /api/v1/vm-sessions/launch`.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CapturedLaunchRequest {
    vm_orchestrator: String,
    vm_name: String,
    #[serde(default)]
    base_image: Option<String>,
    #[serde(default)]
    starting_point_selection: Option<StartingPointSelection>,
    #[serde(default)]
    cpus: Option<u32>,
    #[serde(default)]
    memory_mb: Option<u32>,
    #[serde(default)]
    disk_gb: Option<u32>,
    agent: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    acp_agent_cmd: Option<String>,
    #[serde(default)]
    fs_snapshots: Option<String>,
    #[serde(default)]
    owner_rest_base_url: Option<String>,
    server_url: String,
    #[serde(default)]
    server_ca_pin_sha256: String,
    #[serde(default)]
    org_id: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    enrollment_timeout_ms: Option<u64>,
    #[serde(default)]
    output_files: Vec<String>,
}

#[derive(Default)]
struct MockState {
    received: Vec<CapturedLaunchRequest>,
}

#[derive(Clone, Default)]
struct MockServer {
    inner: Arc<AsyncMutex<MockState>>,
}

impl MockServer {
    async fn received(&self) -> Vec<CapturedLaunchRequest> {
        self.inner.lock().await.received.clone()
    }
}

async fn mock_launch(
    State(mock): State<MockServer>,
    Json(body): Json<CapturedLaunchRequest>,
) -> impl IntoResponse {
    let vm_name = body.vm_name.clone();
    mock.inner.lock().await.received.push(body);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "session_id": format!("vm-session-{}", vm_name),
            "executor_id": vm_name,
            "status": "ready",
            "bootstrap_jti": "synthetic-jti-from-mock",
            "detail": ""
        })),
    )
}

async fn spawn_mock_server() -> (MockServer, String, tokio::task::JoinHandle<()>) {
    let mock = MockServer::default();
    let app = Router::new()
        .route("/api/v1/vm-sessions/launch", post(mock_launch))
        .with_state(mock.clone());

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind 127.0.0.1:0");
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{}", addr);
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (mock, url, join)
}

// ---------------------------------------------------------------------------
// (1) Happy path — thin client POSTs to the right URL with the right body.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cli_thin_client_posts_to_rest_endpoint() {
    let (mock, base_url, _handle) = spawn_mock_server().await;
    let starting_point_selection =
        StartingPointSelection::image_backed("sp-layer4-cli", "sp-artifact-sha256-cli", None)
            .with_build(StartingPointBuildMetadata {
                status: StartingPointBuildStatus::Built,
                materialization_key: Some("materialization-cli".to_string()),
            });

    let req = VmSessionLaunchRestRequest {
        vm_orchestrator: "tart",
        vm_name: "lr3-thin-client-vm",
        allow_kvm: None,
        base_image: Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-test"),
        starting_point_selection: Some(&starting_point_selection),
        cpus: Some(6),
        memory_mb: Some(12_288),
        disk_gb: Some(96),
        agent: "claude",
        prompt: Some("echo hi from inside the VM"),
        task_label: Some("VM smoke test"),
        task_id: Some("parent-task"),
        parent_session_id: Some("parent-session"),
        cwd: Some("/Users/admin/workspace"),
        model: Some("claude-sonnet-4"),
        acp_agent_cmd: None,
        fs_snapshots: Some("agentharborfs"),
        owner_rest_base_url: Some(&base_url),
        server_url: &base_url,
        fleet_url: None,
        server_ca_pin_sha256: "0123456789abcdef",
        org_id: Some("lr3-cli-tenant"),
        project_id: Some("lr3-cli-project"),
        enrollment_timeout_ms: Some(5_000),
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: vec!["target/ah-review/report.json".to_string()],
    };

    let response = launch_vm_session_via_rest(&base_url, &req).await.expect("rest call");

    // (1) Response decoding works end-to-end.
    assert_eq!(response.status, "ready");
    assert_eq!(response.executor_id, "lr3-thin-client-vm");
    assert_eq!(response.session_id, "vm-session-lr3-thin-client-vm");
    assert_eq!(response.bootstrap_jti, "synthetic-jti-from-mock");

    // (2) The mock saw exactly one request with the expected body.
    let captured = mock.received().await;
    assert_eq!(captured.len(), 1, "exactly one POST expected");
    let body = &captured[0];
    assert_eq!(body.vm_orchestrator, "tart");
    assert_eq!(body.vm_name, "lr3-thin-client-vm");
    assert_eq!(
        body.base_image.as_deref(),
        Some("ah-linux-nixos-24.11-agent-harbor:startingpoint-test")
    );
    assert_eq!(
        body.starting_point_selection.as_ref(),
        Some(&starting_point_selection)
    );
    assert_eq!(body.cpus, Some(6));
    assert_eq!(body.memory_mb, Some(12_288));
    assert_eq!(body.disk_gb, Some(96));
    assert_eq!(body.agent, "claude");
    assert_eq!(body.prompt.as_deref(), Some("echo hi from inside the VM"));
    assert_eq!(body.task_id.as_deref(), Some("parent-task"));
    assert_eq!(body.parent_session_id.as_deref(), Some("parent-session"));
    assert_eq!(body.cwd.as_deref(), Some("/Users/admin/workspace"));
    assert_eq!(body.model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(body.fs_snapshots.as_deref(), Some("agentharborfs"));
    assert_eq!(body.owner_rest_base_url.as_deref(), Some(base_url.as_str()));
    assert_eq!(body.server_url, base_url);
    assert_eq!(body.server_ca_pin_sha256, "0123456789abcdef");
    assert_eq!(body.org_id.as_deref(), Some("lr3-cli-tenant"));
    assert_eq!(body.project_id.as_deref(), Some("lr3-cli-project"));
    assert_eq!(body.enrollment_timeout_ms, Some(5_000));
    assert_eq!(body.output_files, vec!["target/ah-review/report.json"]);
}

// ---------------------------------------------------------------------------
// (2) Optional fields skip serialization when None.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cli_thin_client_skips_optional_fields_when_unset() {
    let (mock, base_url, _handle) = spawn_mock_server().await;

    let req = VmSessionLaunchRestRequest {
        vm_orchestrator: "tart",
        vm_name: "lr3-minimal-vm",
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "codex",
        prompt: None,
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        owner_rest_base_url: None,
        server_url: &base_url,
        fleet_url: None,
        server_ca_pin_sha256: "",
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: None,
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch_vm_session_via_rest(&base_url, &req).await.expect("rest call");
    assert_eq!(response.status, "ready");

    let captured = mock.received().await;
    assert_eq!(captured.len(), 1);
    let body = &captured[0];
    assert_eq!(body.prompt, None);
    assert_eq!(body.task_id, None);
    assert_eq!(body.parent_session_id, None);
    assert_eq!(body.base_image, None);
    assert_eq!(body.cpus, None);
    assert_eq!(body.memory_mb, None);
    assert_eq!(body.disk_gb, None);
    assert_eq!(body.owner_rest_base_url, None);
    assert_eq!(body.cwd, None);
    assert_eq!(body.model, None);
    assert_eq!(body.acp_agent_cmd, None);
    assert_eq!(body.fs_snapshots, None);
    assert_eq!(body.org_id, None);
    assert_eq!(body.project_id, None);
    assert_eq!(body.enrollment_timeout_ms, None);
}

// ---------------------------------------------------------------------------
// (3) Boot-error / timeout responses propagate to the caller.
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct StatusEchoServer;

async fn mock_status_echo(Json(body): Json<serde_json::Value>) -> impl IntoResponse {
    let echoed_status = body.get("vm_name").and_then(|v| v.as_str()).unwrap_or("unknown");
    // Map the vm_name prefix to a synthetic status so the test can
    // exercise multiple branches with a single mock.
    let status = if echoed_status.contains("timeout") {
        "timeout"
    } else if echoed_status.contains("error") {
        "error"
    } else {
        "ready"
    };
    let detail = if status == "ready" {
        ""
    } else {
        "synthetic failure for tests"
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "session_id": format!("vm-session-{}", echoed_status),
            "executor_id": echoed_status,
            "status": status,
            "bootstrap_jti": "synthetic-jti",
            "detail": detail
        })),
    )
}

async fn spawn_status_echo_server() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/api/v1/vm-sessions/launch", post(mock_status_echo))
        .with_state(StatusEchoServer);

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind 127.0.0.1:0");
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{}", addr);
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, join)
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_thin_client_propagates_timeout_status() {
    let (base_url, _handle) = spawn_status_echo_server().await;

    let req = VmSessionLaunchRestRequest {
        vm_orchestrator: "tart",
        vm_name: "lr3-timeout-case-vm",
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude",
        prompt: None,
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        owner_rest_base_url: None,
        server_url: &base_url,
        fleet_url: None,
        server_ca_pin_sha256: "",
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: None,
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch_vm_session_via_rest(&base_url, &req).await.expect("rest call");
    assert_eq!(response.status, "timeout");
    assert!(response.detail.contains("synthetic"));
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_thin_client_propagates_error_status() {
    let (base_url, _handle) = spawn_status_echo_server().await;

    let req = VmSessionLaunchRestRequest {
        vm_orchestrator: "tart",
        vm_name: "lr3-error-case-vm",
        allow_kvm: None,
        base_image: None,
        starting_point_selection: None,
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        agent: "claude",
        prompt: None,
        task_label: None,
        task_id: None,
        parent_session_id: None,
        cwd: None,
        model: None,
        acp_agent_cmd: None,
        fs_snapshots: None,
        owner_rest_base_url: None,
        server_url: &base_url,
        fleet_url: None,
        server_ca_pin_sha256: "",
        org_id: None,
        project_id: None,
        enrollment_timeout_ms: None,
        credential_files: Vec::new(),
        credential_env: Vec::new(),
        runtime_env: std::collections::BTreeMap::new(),
        output_files: Vec::new(),
    };

    let response = launch_vm_session_via_rest(&base_url, &req).await.expect("rest call");
    assert_eq!(response.status, "error");
}
