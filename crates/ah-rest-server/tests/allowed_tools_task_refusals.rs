// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/tasks` refuses a per-task tool allow-list (`allowedTools`)
//! wherever the launch would not carry it to the agent
//! (`specs/REST-Service/API.md` § "Per-task tool allow-list"): a session placed
//! on an enrolled executor, whose `ExecuteAgent` has no field for it, and an
//! orchestrated `task_executor.engine` (`agent-harbor`, `manager-harness`),
//! which starts its sub-sessions itself.
//!
//! Driven through the real handler (`create_task_from_body`) over HTTP, so a
//! refusal that exists in `validate_allowed_tools` but is not reached from the
//! handler (the call site passing the wrong placement) is caught here. Each
//! case is paired with the same request without the list, which is not
//! refused for that reason, so the refusal is about the list and not about the
//! rest of the request.
//!
//! No mocks: the real server, configuration and handlers; the server is the
//! read-only dependency set, which starts no task execution (nothing here needs
//! an agent to run).

use std::{collections::HashMap, path::Path};

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

struct Harness {
    base_url: String,
    handle: JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(mode: DeploymentMode, byo_executor_enabled: bool) -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mut config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: mode,
        ..ServerConfig::default()
    };
    config.platform.byo_executor_enabled = byo_executor_enabled;
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Harness {
        base_url,
        handle,
        _tmp: tmp,
    }
}

fn task_body(workspace: &Path, extra: Value) -> Value {
    let mut body = json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
    });
    for (key, value) in extra.as_object().expect("object") {
        body[key] = value.clone();
    }
    body
}

async fn post_task(harness: &Harness, body: &Value) -> (StatusCode, String) {
    let response = Client::new()
        .post(format!("{}/api/v1/tasks", harness.base_url))
        .json(body)
        .send()
        .await
        .expect("post");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// Refused with the list, and the same request without it is not refused for it.
async fn assert_refused_only_with_the_list(harness: &Harness, body: Value, needle: &str) {
    let mut with_list = body.clone();
    with_list["allowedTools"] = json!(["Read", "Grep"]);
    let (status, text) = post_task(harness, &with_list).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(
        text.contains(needle),
        "the refusal names the reason ({needle}): {text}"
    );
    let (status, text) = post_task(harness, &body).await;
    assert!(
        !text.contains("allowedTools"),
        "without the list the request is not refused for one: {status} {text}"
    );
}

/// A single-user hub places a task that names an enrolled executor on it
/// (`agentHarbor.executorId`); that launch carries no list, so a task with one
/// is refused before it is placed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_placed_on_an_enrolled_executor_is_refused_its_allow_list() {
    let harness = spawn_server(DeploymentMode::SingleUser, true).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let mut labels = HashMap::new();
    labels.insert("agentHarbor.executorId", "byo-executor-a");
    let body = task_body(workspace.path(), json!({ "labels": labels }));
    assert_refused_only_with_the_list(&harness, body, "enrolled executor").await;
}

/// An orchestrated engine starts its sub-sessions itself, without the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orchestrated_task_is_refused_its_allow_list() {
    let harness = spawn_server(DeploymentMode::SingleUser, false).await;
    let workspace = tempfile::tempdir().expect("workspace");
    for engine in ["agent-harbor", "manager-harness"] {
        let body = task_body(
            workspace.path(),
            json!({ "taskExecutor": { "engine": engine } }),
        );
        assert_refused_only_with_the_list(&harness, body, "engine 'native'").await;
    }
    // A native task with the list is accepted (the control for the refusal).
    let mut native = task_body(
        workspace.path(),
        json!({ "taskExecutor": { "engine": "native" } }),
    );
    native["allowedTools"] = json!(["Read"]);
    let (status, text) = post_task(&harness, &native).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
}
